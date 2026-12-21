use crate::manifest::{
    DISK_GUID, GPT_BACKUP_SECTORS, Image, Partition, Payload, SECTOR, SYSTEM_START, System,
    hash_range,
};
use crate::{Result, RunError, ext4, media, tools, uboot};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

const HEADER_BYTES: usize = 4 * 1024 * 1024;
/// Buffer for streaming an image to the device and for the zero tail. Large,
/// so the eMMC sees big sequential writes instead of io::copy's 8 KiB chunks.
const COPY_BUF: usize = 4 * 1024 * 1024;
/// Alignment for the O_DIRECT buffer, offset and length. A page is safe for
/// every eMMC block size (the card reports 512-byte logical sectors).
const DIRECT_ALIGN: usize = 4096;
const FIRST_USABLE: u64 = 34;

#[derive(Deserialize)]
struct Report {
    partitiontable: Table,
}

#[derive(Deserialize)]
struct Table {
    label: String,
    id: String,
    device: String,
    unit: String,
    sectorsize: u64,
    firstlba: u64,
    lastlba: u64,
    partitions: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    node: String,
    start: u64,
    size: u64,
    #[serde(rename = "type")]
    kind: String,
    uuid: String,
    name: Option<String>,
    #[serde(default)]
    attrs: String,
}

impl Table {
    fn read(path: &Path) -> Result<Self> {
        let output = tools::checked("sfdisk", &["--json", tools::text_path(path)?], None)?;
        let table = serde_json::from_slice::<Report>(&output)?.partitiontable;
        if table.label != "gpt" || table.unit != "sectors" || table.sectorsize != SECTOR {
            return Err("expected a GPT disk with 512-byte logical sectors".into());
        }
        Ok(table)
    }

    fn entries(&self) -> Result<Vec<Partition>> {
        self.partitions
            .iter()
            .map(|entry| {
                let number = entry
                    .node
                    .strip_prefix(&self.device)
                    .ok_or("sfdisk partition node is outside the disk")?
                    .trim_start_matches('p')
                    .parse()?;
                Ok(Partition {
                    number,
                    start: entry.start,
                    sectors: entry.size,
                    kind: entry.kind.to_ascii_uppercase(),
                    uuid: entry.uuid.to_ascii_uppercase(),
                    name: entry.name.clone().unwrap_or_default(),
                    attrs: entry.attrs.clone(),
                })
            })
            .collect()
    }
}

pub struct Plan {
    sectors: u64,
    last_usable: u64,
    entries: Vec<Partition>,
    counter_reset: Vec<u8>,
    environment_policy: &'static str,
    single: bool,
}

impl Plan {
    pub fn check(
        disk: &mut File,
        disk_path: &Path,
        sectors: u64,
        payload: &Payload,
        emmc: bool,
    ) -> Result<Self> {
        if sectors < payload.min_sectors || sectors.checked_mul(SECTOR).is_none() {
            return Err(format!(
                "eMMC has {sectors} sectors, needs at least {}",
                payload.min_sectors
            )
            .into());
        }

        let mut tag = [0; 4];
        read_at(disk, 7_168 * SECTOR, &mut tag)?;
        if tag != *b"DVKR" {
            return Err("vendor storage tag DVKR is missing at LBA 7168".into());
        }

        let table = Table::read(disk_path)?;
        let mut entries = table.entries()?;
        entries.retain(|entry| entry.number <= 2);
        entries.sort_by_key(|entry| entry.number);
        if entries.len() != 2 {
            return Err("GPT must contain both on-device loader entries".into());
        }
        for (number, name, start) in [(1, "uboot", 16_384), (2, "trust", 24_576)] {
            if !entries.iter().any(|entry| {
                entry.number == number
                    && entry.name == name
                    && entry.start == start
                    && entry.sectors == 8192
            }) {
                return Err(format!(
                    "missing required GPT entry {number} ({name}, LBA {start}, 8192 sectors)"
                )
                .into());
            }
        }
        entries.extend(payload.partitions.iter().cloned());
        let single = matches!(payload.system, System::Armbian { .. });
        if single {
            tools::find("e2fsck")?;
            tools::find("resize2fs")?;
            if !emmc {
                tools::find("dd")?;
            }
            entries[2].sectors = sectors - GPT_BACKUP_SECTORS - SYSTEM_START;
        }
        let uuids: BTreeSet<_> = entries.iter().map(|entry| entry.uuid.as_str()).collect();
        if uuids.len() != entries.len() || uuids.contains(DISK_GUID) {
            return Err("copied GPT entries conflict with deploy GUIDs".into());
        }

        let mut env = vec![0; uboot::SIZE];
        read_at(disk, uboot::OFFSET, &mut env)?;
        let counter_reset = uboot::prepare_counter(&env, emmc)
            .map_err(|error| format!("current eMMC environment: {error}"))?;
        Ok(Self {
            sectors,
            last_usable: sectors - GPT_BACKUP_SECTORS - 1,
            entries,
            counter_reset,
            environment_policy: payload.system.environment_policy(),
            single,
        })
    }

    pub fn summary(&self, device: &Path) -> String {
        let mut summary = format!(
            "Target {} ({} sectors of {SECTOR} bytes)\n",
            device.display(),
            self.sectors
        );
        for entry in &self.entries {
            writeln!(
                summary,
                "  GPT {} {}: LBA {} + {} sectors ({})",
                entry.number, entry.name, entry.start, entry.sectors, entry.uuid
            )
            .unwrap();
        }
        writeln!(
            summary,
            "  Discard LBAs {SYSTEM_START}–{} inclusive",
            self.last_usable
        )
        .unwrap();
        if self.single {
            summary.push_str("  Write and verify rootfs.ext4 on entry 3, then grow ext4\n");
        } else {
            summary.push_str("  Clear the first 4 MiB of entries 5–7\n");
            summary.push_str(
                "  Write and verify boot.vfat to entry 3 and rootfs.squashfs to entry 4\n",
            );
        }
        writeln!(
            summary,
            "  Commit {} at offset {:#x} after verification",
            self.environment_policy,
            uboot::OFFSET
        )
        .unwrap();
        summary
    }

    fn script(&self) -> String {
        let mut script = format!(
            "label: gpt\nlabel-id: {DISK_GUID}\nunit: sectors\nfirst-lba: {FIRST_USABLE}\nlast-lba: {}\ntable-length: 128\n\n",
            self.last_usable
        );
        for entry in &self.entries {
            writeln!(
                script,
                "start={}, size={}, type={}, uuid={}, name=\"{}\", attrs=\"{}\"",
                entry.start, entry.sectors, entry.kind, entry.uuid, entry.name, entry.attrs
            )
            .unwrap();
        }
        script
    }

    pub fn apply(
        &self,
        disk: &mut File,
        payload: &mut Payload,
        emmc: Option<&Path>,
        log: &mut dyn FnMut(&str),
    ) -> std::result::Result<(), RunError> {
        let image_fd = tools::fd_path(disk);
        let disk_path = tools::text_path(emmc.unwrap_or(&image_fd))?;
        let discard_tool = if emmc.is_some() {
            "blkdiscard"
        } else {
            "fallocate"
        };
        tools::find(discard_tool)?;

        let discard_offset = (SYSTEM_START * SECTOR).to_string();
        let discard_size = ((self.last_usable - SYSTEM_START + 1) * SECTOR).to_string();
        let mut discard_args = if emmc.is_some() {
            // The updater holds an exclusive block-device claim for the transaction.
            // Reuse it instead of asking blkdiscard to make a second claim.
            vec!["--force"]
        } else {
            vec!["--punch-hole", "--keep-size"]
        };
        discard_args.extend([
            "--offset",
            &discard_offset,
            "--length",
            &discard_size,
            disk_path,
        ]);

        log("Resetting usbupd_try");
        let counter_reset = if emmc.is_some() {
            tools::checked("fw_setenv", &["usbupd_try", "0"], None).map(|_| ())
        } else {
            write_at(disk, uboot::OFFSET, &self.counter_reset)
        };
        RunError::write("reset usbupd_try", counter_reset)?;
        let mut env = vec![0; uboot::SIZE];
        RunError::verify(
            "read back USB boot counter",
            (|| {
                disk.sync_all()?;
                read_at(disk, uboot::OFFSET, &mut env)?;
                if env == self.counter_reset {
                    Ok(())
                } else {
                    uboot::compare_variables(&self.counter_reset, &env)
                }
            })(),
        )?;

        log("Writing GPT");
        RunError::write(
            "write GPT",
            tools::checked(
                "sfdisk",
                &[
                    "--no-reread",
                    "--no-tell-kernel",
                    "--wipe",
                    "never",
                    "--wipe-partitions",
                    "never",
                    disk_path,
                ],
                Some(self.script().as_bytes()),
            ),
        )?;
        log("Discarding old system and data regions");
        RunError::write(
            "discard old payload regions",
            tools::checked(discard_tool, &discard_args, None),
        )?;
        RunError::verify("read back GPT", self.verify_gpt(Path::new(disk_path)))?;
        log("GPT verified");

        match &mut payload.system {
            System::ShadowSlots { boot } => {
                let zeros = vec![0; HEADER_BYTES];
                let mut readback = vec![0; HEADER_BYTES];
                for entry in &self.entries[4..] {
                    log(&format!("Clearing entry {} ({})", entry.number, entry.name));
                    let offset = entry.start * SECTOR;
                    RunError::write("clear spare or data header", write_at(disk, offset, &zeros))?;
                    RunError::verify(
                        "read back cleared header",
                        read_at(disk, offset, &mut readback).and_then(|()| {
                            if readback != zeros {
                                return Err(
                                    format!("entry {} header is not zeroed", entry.number).into()
                                );
                            }
                            Ok(())
                        }),
                    )?;
                    log(&format!(
                        "Cleared header verified on entry {}",
                        entry.number
                    ));
                }
                let boot_tail = self.entries[2].sectors * SECTOR - boot.size;
                write_image(
                    disk,
                    boot,
                    self.entries[2].start * SECTOR,
                    boot_tail,
                    "entry 3",
                    log,
                )?;
                write_image(
                    disk,
                    &mut payload.root,
                    self.entries[3].start * SECTOR,
                    0,
                    "entry 4",
                    log,
                )?;
            }
            System::Armbian { filesystem } => {
                let entry = &self.entries[2];
                let offset = entry.start * SECTOR;
                write_image(disk, &mut payload.root, offset, 0, "entry 3", log)?;
                log("Growing ext4 on entry 3");
                if let Some(emmc) = emmc {
                    grow_on_emmc(disk, emmc, entry)?;
                    RunError::verify("check GPT after resize", self.verify_gpt(emmc))?;
                } else {
                    ext4::grow_simulated(disk, entry.start, entry.sectors, *filesystem)?;
                }
                RunError::verify(
                    "verify grown ext4",
                    (|| {
                        drop_cache(disk, offset, 4096)?;
                        filesystem.check_grown(ext4::Filesystem::read(disk, offset)?, entry.sectors)
                    })(),
                )?;
                log("Grown ext4 verified on entry 3");
            }
        }
        let policy = self.environment_policy;
        log(&format!("Writing clean {policy} environment"));
        RunError::write(
            "write final environment",
            write_at(disk, uboot::OFFSET, &payload.environment),
        )?;
        RunError::verify(
            "read back final environment",
            drop_cache(disk, uboot::OFFSET, uboot::SIZE as u64)
                .and_then(|()| read_at(disk, uboot::OFFSET, &mut env))
                .and_then(|()| {
                    uboot::compare_variables(&payload.environment, &env)?;
                    if env != payload.environment {
                        return Err("serialized environment differs from verified image".into());
                    }
                    Ok(())
                }),
        )?;
        log(&format!("Clean {policy} environment verified"));
        Ok(())
    }

    fn verify_gpt(&self, target: &Path) -> Result<()> {
        let table = Table::read(target)?;
        if !table.id.eq_ignore_ascii_case(DISK_GUID)
            || table.firstlba != FIRST_USABLE
            || table.lastlba != self.last_usable
            || table.entries()? != self.entries
        {
            return Err("GPT read-back differs from the deploy plan".into());
        }
        tools::checked("sfdisk", &["--verify", tools::text_path(target)?], None)?;
        Ok(())
    }
}

fn grow_on_emmc(
    disk: &mut File,
    emmc: &Path,
    entry: &Partition,
) -> std::result::Result<(), RunError> {
    // BLKRRPART on the exclusive disk descriptor refreshes the kernel's partition geometry.
    const BLKRRPART: libc::c_ulong = 0x125f;
    RunError::write(
        "rescan the eMMC partitions",
        (|| {
            disk.sync_all()?;
            if unsafe { libc::ioctl(disk.as_raw_fd(), BLKRRPART) } == -1 {
                return Err(io::Error::last_os_error().into());
            }
            Ok(())
        })(),
    )?;

    let partition = RunError::verify(
        "check the kernel's entry 3",
        (|| {
            let sysfs = Path::new("/sys/class/block/mmcblk1p3");
            if fs::read_to_string(sysfs.join("start"))?
                .trim()
                .parse::<u64>()?
                != entry.start
                || fs::read_to_string(sysfs.join("size"))?
                    .trim()
                    .parse::<u64>()?
                    != entry.sectors
            {
                return Err("kernel partition geometry differs from the verified GPT".into());
            }
            media::device_node(sysfs)
        })(),
    )?;

    let rdev = RunError::verify(
        "check the eMMC descriptor",
        disk.metadata()
            .map(|metadata| metadata.rdev())
            .map_err(Into::into),
    )?;
    // The deploy lock still serializes installs while e2fsprogs claims entry 3.
    let read_only = RunError::write(
        "release the eMMC claim for e2fsprogs",
        File::open(tools::fd_path(disk)).map_err(Into::into),
    )?;
    *disk = read_only;
    ext4::grow(&partition)?;

    *disk = RunError::write(
        "reclaim the eMMC before committing the environment",
        (|| {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW)
                .open(emmc)?;
            if file.metadata()?.rdev() != rdev {
                return Err("the eMMC node changed during resize".into());
            }
            Ok(file)
        })(),
    )?;
    Ok(())
}

fn read_at(disk: &mut File, offset: u64, buffer: &mut [u8]) -> Result<()> {
    disk.seek(SeekFrom::Start(offset))?;
    disk.read_exact(buffer)?;
    Ok(())
}

fn write_at(disk: &mut File, offset: u64, buffer: &[u8]) -> Result<()> {
    disk.seek(SeekFrom::Start(offset))?;
    disk.write_all(buffer)?;
    disk.sync_all()?;
    Ok(())
}

/// True when the open file is a block device (the real eMMC), where O_DIRECT
/// works; false for the regular files the simulation tests write to.
fn is_block_device(disk: &File) -> bool {
    disk.metadata()
        .map(|m| m.file_type().is_block_device())
        .unwrap_or(false)
}

/// Read from `source` until `buf` is full or the input ends, returning the
/// number of bytes filled (short only at end of input). Lets us hand O_DIRECT
/// whole aligned buffers even when a single read returns less.
fn fill(source: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let read = source.read(&mut buf[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

/// Write `image` at byte `offset` of `disk`, then `zero_tail` zero bytes,
/// and read both back from the device to check the SHA-256 and the zeros.
/// Shared by the installer (whole eMMC) and the updater (one partition).
pub fn write_image(
    disk: &mut File,
    image: &mut Image,
    offset: u64,
    zero_tail: u64,
    target: &str,
    log: &mut dyn FnMut(&str),
) -> std::result::Result<(), RunError> {
    // Reopen the same device with O_DIRECT so the image's full 4 MiB chunks go
    // straight to the eMMC: several hundred MiB written once should not pass
    // through the page cache and push the running system's pages out. A
    // regular file (the simulation tests), the short final chunk and the zero
    // tail stay on the buffered `disk` fd.
    let direct = if is_block_device(disk) {
        OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(format!("/proc/self/fd/{}", disk.as_raw_fd()))
            .ok()
    } else {
        None
    };
    log(&format!(
        "Writing {} to {target}{}",
        image.name,
        if direct.is_some() { " (O_DIRECT)" } else { "" }
    ));
    let length = image.size + zero_tail;
    RunError::write(
        image.name,
        (|| {
            let mut direct = direct;
            let mut backing = vec![0u8; COPY_BUF + DIRECT_ALIGN];
            let shift = backing.as_ptr().align_offset(DIRECT_ALIGN);
            let buffer = &mut backing[shift..shift + COPY_BUF];
            if let Some(d) = direct.as_mut() {
                d.seek(SeekFrom::Start(offset))?;
            }
            disk.seek(SeekFrom::Start(offset))?;
            let mut source = (&mut image.file).take(image.size);
            let mut copied = 0u64;
            loop {
                let filled = fill(&mut source, buffer)?;
                if filled == 0 {
                    break;
                }
                // A full aligned buffer goes out via O_DIRECT; a short final
                // chunk finishes on the buffered fd at the same offset.
                match direct.as_mut() {
                    Some(d) if filled == COPY_BUF => d.write_all(&buffer[..filled])?,
                    _ => {
                        disk.seek(SeekFrom::Start(offset + copied))?;
                        disk.write_all(&buffer[..filled])?;
                    }
                }
                copied += filled as u64;
            }
            if copied != image.size {
                return Err("payload image shrank during copy".into());
            }
            if zero_tail > 0 {
                buffer.fill(0);
                disk.seek(SeekFrom::Start(offset + copied))?;
                let mut remaining = zero_tail;
                while remaining > 0 {
                    let want = remaining.min(COPY_BUF as u64) as usize;
                    disk.write_all(&buffer[..want])?;
                    remaining -= want as u64;
                }
            }
            if let Some(d) = direct.as_mut() {
                d.sync_all()?;
            }
            disk.sync_all()?;
            Ok(())
        })(),
    )?;
    RunError::verify(
        image.name,
        (|| {
            drop_cache(disk, offset, length)?;
            disk.seek(SeekFrom::Start(offset))?;
            image.check(&hash_range(&mut *disk, image.size)?)?;
            let mut zeros = [0; 8192];
            let mut tail = disk.take(zero_tail);
            while tail.limit() != 0 {
                let read = tail.read(&mut zeros)?;
                if read == 0 || zeros[..read].iter().any(|byte| *byte != 0) {
                    return Err("boot partition tail was not cleared".into());
                }
            }
            Ok(())
        })(),
    )?;
    log(&format!("Verified {} on {target}", image.name));
    Ok(())
}

/// Evict the written range from the page cache, so that the read-back
/// comes from the device rather than from the pages just written.
pub fn drop_cache(disk: &File, offset: u64, length: u64) -> Result<()> {
    use std::os::fd::AsRawFd;
    let (Ok(offset), Ok(length)) = (i64::try_from(offset), i64::try_from(length)) else {
        return Err("read-back range does not fit in off_t".into());
    };
    // SAFETY: plain syscall on a descriptor this function borrows.
    let status =
        unsafe { libc::posix_fadvise(disk.as_raw_fd(), offset, length, libc::POSIX_FADV_DONTNEED) };
    if status != 0 {
        return Err(format!("posix_fadvise: {}", io::Error::from_raw_os_error(status)).into());
    }
    Ok(())
}
