use crate::{Result, ext4, open_regular, uboot};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const SECTOR: u64 = 512;
pub const MIN_EMMC_SECTORS: u64 = 15_269_888;
pub const DISK_GUID: &str = "534C4756-0000-4000-8001-000000000000";
pub const SYSTEM_START: u64 = 32_768;
pub const GPT_BACKUP_SECTORS: u64 = 33;
const EFI: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
const LINUX: &str = "0FC63DAF-8483-4772-8E79-3D69D8477DE4";

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct Partition {
    pub number: u8,
    pub start: u64,
    pub sectors: u64,
    pub kind: String,
    pub uuid: String,
    pub name: String,
    pub attrs: String,
}

pub fn full_layout() -> Vec<Partition> {
    [
        (3, 32_768, 229_376, "boot-1", EFI),
        (4, 262_144, 2_097_152, "rootfs-1", LINUX),
        (5, 2_359_296, 229_376, "boot-2", EFI),
        (6, 2_588_672, 2_097_152, "rootfs-2", LINUX),
        (7, 4_685_824, 2_097_152, "sgdata", LINUX),
    ]
    .into_iter()
    .map(|(number, start, sectors, name, kind)| Partition {
        number,
        start,
        sectors,
        kind: kind.into(),
        uuid: format!("534C4756-0000-4000-8001-{number:012}"),
        name: name.into(),
        attrs: if kind == EFI {
            "LegacyBIOSBootable"
        } else {
            ""
        }
        .into(),
    })
    .collect()
}

pub fn single_partition(sectors: u64) -> Partition {
    Partition {
        number: 3,
        start: SYSTEM_START,
        sectors,
        kind: LINUX.into(),
        uuid: "534C4756-0000-4000-8001-000000000003".into(),
        name: "rootfs".into(),
        attrs: String::new(),
    }
}

fn partition_record(part: &Partition, size: &str) -> String {
    format!(
        "{},{size},{},{},{},{}",
        part.start, part.kind, part.uuid, part.name, part.attrs
    )
}

pub struct Image {
    pub name: &'static str,
    pub size: u64,
    pub sha256: String,
    pub file: File,
}

impl Image {
    pub fn check(&self, calculated: &str) -> Result<()> {
        if calculated != self.sha256 {
            return Err(format!("{} SHA-256 mismatch (got {calculated})", self.name).into());
        }
        Ok(())
    }
}

pub enum System {
    ShadowSlots { boot: Image },
    Armbian { filesystem: ext4::Filesystem },
}

impl System {
    pub fn description(&self) -> &'static str {
        match self {
            Self::ShadowSlots { .. } => "ab-full / shadow-slot-a",
            Self::Armbian { .. } => "single-full / armbian",
        }
    }

    pub fn environment_policy(&self) -> &'static str {
        match self {
            Self::ShadowSlots { .. } => "shadow-ab",
            Self::Armbian { .. } => "single-extlinux",
        }
    }

    pub fn environment_filename(&self) -> &'static str {
        match self {
            Self::ShadowSlots { .. } => "u-boot-env-shadow-ab.bin",
            Self::Armbian { .. } => "u-boot-env-single-extlinux.bin",
        }
    }
}

pub struct Payload {
    pub version: String,
    pub provenance: String,
    pub min_sectors: u64,
    pub partitions: Vec<Partition>,
    pub system: System,
    pub root: Image,
    pub environment: Vec<u8>,
    pub environment_sha256: String,
}

impl Payload {
    pub fn verify(dir: &Path) -> Result<Self> {
        let path = dir.join("manifest");
        let mut contents = String::new();
        open_regular(&path, false)?
            .take(16 * 1024 + 1)
            .read_to_string(&mut contents)?;
        if contents.len() > 16 * 1024 {
            return Err("manifest is larger than 16 KiB".into());
        }

        let mut fields = BTreeMap::new();
        for (index, line) in contents.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("manifest line {} needs key=value", index + 1))?;
            if fields.insert(key, value).is_some() {
                return Err(format!("duplicate manifest field {key}").into());
            }
        }

        expect(&mut fields, "format", "1")?;
        expect(&mut fields, "target", "full-disk")?;
        let armbian = match field(&mut fields, "mode")? {
            "ab-full" => {
                expect(&mut fields, "profile", "shadow-slot-a")?;
                expect(&mut fields, "build_system", "yocto")?;
                expect(&mut fields, "branch", "wrynose")?;
                false
            }
            "single-full" => {
                expect(&mut fields, "profile", "armbian")?;
                expect(&mut fields, "build_system", "armbian")?;
                true
            }
            mode => return Err(format!("unsupported manifest mode {mode}").into()),
        };
        let provenance_prefix = if armbian {
            format!("armbian/{}", field(&mut fields, "branch")?)
        } else {
            "yocto/wrynose".into()
        };
        let version = field(&mut fields, "version")?.to_owned();
        let commit = field(&mut fields, "commit")?;
        let date = field(&mut fields, "date")?;
        let provenance = format!("{provenance_prefix} {commit} ({date})");
        let min_sectors = field(&mut fields, "min_emmc_sectors")?.parse::<u64>()?;
        if min_sectors < MIN_EMMC_SECTORS {
            return Err(format!("min_emmc_sectors must be at least {MIN_EMMC_SECTORS}").into());
        }

        let (partitions, system, root) = if armbian {
            let capacity = (min_sectors - GPT_BACKUP_SECTORS - SYSTEM_START)
                .checked_mul(SECTOR)
                .ok_or("Armbian target size overflows")?;
            let entry = single_partition(capacity / SECTOR);
            expect(&mut fields, "part.3", &partition_record(&entry, "end"))?;
            let mut root = verify_image(
                dir,
                field(&mut fields, "image.3")?,
                "rootfs.ext4",
                2048..=capacity,
            )?;
            let filesystem = ext4::Filesystem::read(&mut root.file, 0)?;
            if !root.size.is_multiple_of(SECTOR) || filesystem.size() > root.size {
                return Err("rootfs.ext4 size does not match the ext4 filesystem".into());
            }
            root.file.rewind()?;
            (vec![entry], System::Armbian { filesystem }, root)
        } else {
            let partitions = full_layout();
            for part in &partitions {
                let key = format!("part.{}", part.number);
                let expected = partition_record(part, &part.sectors.to_string());
                if !field(&mut fields, &key)?.eq_ignore_ascii_case(&expected) {
                    return Err(
                        format!("{key} must match the shadow-slot-a layout ({expected})").into(),
                    );
                }
            }
            let (boot, root) = verify_slot(dir, &mut fields, &partitions)?;
            (partitions, System::ShadowSlots { boot }, root)
        };
        expect(&mut fields, "final_env", system.environment_policy())?;
        let env = field(&mut fields, "environment")?;
        if let Some(key) = fields.keys().next() {
            return Err(format!("unknown manifest field {key}").into());
        }

        let env_size = uboot::SIZE as u64;
        let mut env = verify_image(dir, env, system.environment_filename(), env_size..=env_size)?;
        let mut environment = vec![0; uboot::SIZE];
        env.file.read_exact(&mut environment)?;
        let environment_sha256 = format!("{:x}", Sha256::digest(&environment));
        env.check(&environment_sha256)?;
        if armbian {
            uboot::check_single_extlinux(&environment)?;
        } else {
            uboot::check_final(&environment)?;
        }

        Ok(Self {
            version,
            provenance,
            min_sectors,
            partitions,
            system,
            root,
            environment,
            environment_sha256,
        })
    }
}

fn verify_slot(
    dir: &Path,
    fields: &mut BTreeMap<&str, &str>,
    partitions: &[Partition],
) -> Result<(Image, Image)> {
    let boot_capacity = partitions[0].sectors * SECTOR;
    let mut boot = verify_image(
        dir,
        field(fields, "image.3")?,
        "boot.vfat",
        SECTOR..=boot_capacity,
    )?;
    let mut boot_sector = [0; SECTOR as usize];
    boot.file.read_exact(&mut boot_sector)?;
    if &boot_sector[54..62] != b"FAT16   " || boot_sector[510..] != [0x55, 0xaa] {
        return Err("boot.vfat is missing the Wrynose FAT16 boot sector".into());
    }
    boot.file.rewind()?;

    let mut root = verify_image(
        dir,
        field(fields, "image.4")?,
        "rootfs.squashfs",
        96..=partitions[1].sectors * SECTOR,
    )?;
    let mut magic = [0; 4];
    root.file.read_exact(&mut magic)?;
    if magic != *b"hsqs" {
        return Err("rootfs.squashfs is missing the SquashFS signature".into());
    }
    root.file.rewind()?;

    Ok((boot, root))
}

fn expect(fields: &mut BTreeMap<&str, &str>, key: &str, expected: &str) -> Result<()> {
    if field(fields, key)? != expected {
        return Err(format!("manifest {key} must be {expected}").into());
    }
    Ok(())
}

fn field<'a>(fields: &mut BTreeMap<&str, &'a str>, key: &str) -> Result<&'a str> {
    fields
        .remove(key)
        .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
        .ok_or_else(|| format!("missing or invalid manifest field {key}").into())
}

fn verify_image(
    dir: &Path,
    record: &str,
    name: &'static str,
    allowed_size: std::ops::RangeInclusive<u64>,
) -> Result<Image> {
    let [filename, size, hash] = record
        .split(',')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| format!("{name}: expected filename,byte size,SHA-256 in manifest"))?;
    if filename != name {
        return Err(format!("expected image filename {name}, got {filename}").into());
    }
    let size = size.parse::<u64>()?;
    if !allowed_size.contains(&size) {
        return Err(format!("{name}: size {size} is outside {allowed_size:?} bytes").into());
    }
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{name}: invalid SHA-256 in manifest").into());
    }

    let file = open_regular(&dir.join(name), false)?;
    let observed = file.metadata()?.len();
    if observed != size {
        return Err(format!("{name}: expected {size} bytes, found {observed}").into());
    }
    let mut image = Image {
        name,
        size,
        sha256: hash.to_ascii_lowercase(),
        file,
    };
    let calculated = hash_range(&mut image.file, size)?;
    image.check(&calculated)?;
    image.file.seek(SeekFrom::Start(0))?;
    Ok(image)
}

pub fn hash_range(reader: impl Read, size: u64) -> Result<String> {
    // A large buffer so reading a freshly written image back from eMMC uses
    // big sequential reads, not the 8 KiB chunks io::copy would issue.
    const HASH_BUF: usize = 4 * 1024 * 1024;
    let mut digest = Sha256::new();
    let mut reader = reader.take(size);
    let mut buffer = vec![0u8; HASH_BUF];
    let mut hashed = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        hashed += read as u64;
    }
    if hashed != size {
        return Err("unexpected end of image while hashing".into());
    }
    Ok(format!("{:x}", digest.finalize()))
}
