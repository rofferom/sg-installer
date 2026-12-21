use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const SECTOR: u64 = 512;
const DISK_SECTORS: u64 = 15_269_888;
const ENV_OFFSET: u64 = 0x3f8000;

fn env_image(entries: &[u8]) -> Vec<u8> {
    let mut data = entries.to_vec();
    data.resize(0x8000 - 4, 0xff);
    let mut bytes = crc32fast::hash(&data).to_le_bytes().to_vec();
    bytes.extend(data);
    bytes
}

fn read(disk: &File, offset: u64, size: usize) -> Vec<u8> {
    let mut buffer = vec![0; size];
    disk.read_exact_at(&mut buffer, offset).unwrap();
    buffer
}

fn require(output: Output, code: i32) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}\n{stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    stderr.into_owned()
}

fn preinstalled_disk(target: &Path, sectors: u64) -> File {
    let disk = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(target)
        .unwrap();
    disk.set_len(sectors * SECTOR).unwrap();
    let mut sfdisk = Command::new("sfdisk")
        .args(["--quiet", "--no-tell-kernel", "--wipe", "never"])
        .arg(target)
        .stdin(Stdio::piped())
        .spawn()
        .or_else(|_| {
            Command::new("/usr/sbin/sfdisk")
                .args(["--quiet", "--no-tell-kernel", "--wipe", "never"])
                .arg(target)
                .stdin(Stdio::piped())
                .spawn()
        })
        .unwrap();
    sfdisk
        .stdin
        .take()
        .unwrap()
        .write_all(
            b"label: gpt\nstart=16384,size=8192,type=L,name=uboot,attrs=\"GUID:60\"\nstart=24576,size=8192,type=L,name=trust\nstart=32768,size=229376,type=U,name=oldboot\n",
        )
        .unwrap();
    assert!(sfdisk.wait().unwrap().success());
    disk
}

fn run(work: &Path) {
    let old = env_image(
        b"bootcmd=run shadow_bootcmd\0usbupd_try=1\0bare-record\0=empty-name\0bootcmd=run usbupd_boot\0usbupd_try=2\0\0",
    );
    let clean = env_image(b"bootcmd=run sg_bootcmd\0sg_cur=a\0sg_next=a\0sg_try=0\0sg_limit=3\0sg_bootcmd=echo fixture\0\0");
    let target = work.join("eMMC image");
    let disk = preinstalled_disk(&target, DISK_SECTORS);
    disk.write_all_at(&old, ENV_OFFSET).unwrap();
    let protected: [(u64, &[u8]); 4] = [
        (64, b"id block"),
        (7_168, b"DVKR identity"),
        (16_384, b"uboot"),
        (24_576, b"trust"),
    ];
    let discard = [2_359_296, 2_588_672, 4_685_824, 14_328_125];
    for (lba, bytes) in protected {
        disk.write_all_at(bytes, lba * SECTOR).unwrap();
    }
    for lba in discard {
        disk.write_all_at(b"old metadata", lba * SECTOR).unwrap();
    }

    let boot = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(work.join("boot.vfat"))
        .unwrap();
    let boot_size = 8 * 1024 * 1024;
    let boot_tail = 32_768 * SECTOR + boot_size;
    disk.write_all_at(b"old boot tail", boot_tail).unwrap();
    boot.set_len(boot_size).unwrap();
    boot.write_all_at(b"boot image", 0).unwrap();
    boot.write_all_at(b"FAT16   ", 54).unwrap();
    boot.write_all_at(&[0x55, 0xaa], 510).unwrap();
    let boot_hash = {
        let mut digest = Sha256::new();
        io::copy(&mut (&boot).take(boot_size), &mut digest).unwrap();
        format!("{:x}", digest.finalize())
    };
    let mut root = [0; 96];
    root[..4].copy_from_slice(b"hsqs");
    fs::write(work.join("rootfs.squashfs"), root).unwrap();
    fs::write(work.join("u-boot-env-shadow-ab.bin"), &clean).unwrap();
    fs::write(
        work.join("manifest"),
        include_str!("../examples/manifest")
            .replace("BOOT_BYTES", &boot_size.to_string())
            .replace("BOOT_SHA256", &boot_hash)
            .replace("ROOT_BYTES", &root.len().to_string())
            .replace("ROOT_SHA256", &format!("{:x}", Sha256::digest(root)))
            .replace("ENV_SHA256", &format!("{:x}", Sha256::digest(&clean))),
    )
    .unwrap();

    let installer = |verb| {
        Command::new(env!("CARGO_BIN_EXE_sg-installer"))
            .arg(verb)
            .arg(work)
            .arg(&target)
            .output()
            .unwrap()
    };

    let primary_gpt = read(&disk, 0, (34 * SECTOR) as usize);
    require(installer("plan"), 0);
    assert_eq!(read(&disk, 0, primary_gpt.len()), primary_gpt);
    let mut corrupt = root;
    corrupt[4] = 1;
    fs::write(work.join("rootfs.squashfs"), corrupt).unwrap();
    let failure = require(installer("simulate"), 1);
    assert!(
        failure.contains("rootfs.squashfs SHA-256 mismatch"),
        "{failure}"
    );
    assert_eq!(read(&disk, 0, primary_gpt.len()), primary_gpt);
    assert_eq!(read(&disk, ENV_OFFSET, old.len()), old);
    fs::write(work.join("rootfs.squashfs"), root).unwrap();

    require(installer("simulate"), 0);
    assert_eq!(read(&disk, ENV_OFFSET, clean.len()), clean);
    assert_eq!(read(&disk, 32_768 * SECTOR, 10), b"boot image");
    assert_eq!(read(&disk, 262_144 * SECTOR, root.len()), root);
    assert_eq!(read(&disk, boot_tail, 16), [0; 16]);
    for (lba, bytes) in protected {
        assert_eq!(read(&disk, lba * SECTOR, bytes.len()), bytes);
    }
    for lba in discard {
        assert_eq!(read(&disk, lba * SECTOR, 16), [0; 16]);
    }
    let backup = read(&disk, (DISK_SECTORS - 1) * SECTOR, SECTOR as usize);
    assert_eq!(&backup[..8], b"EFI PART");
    let length = u32::from_le_bytes(backup[12..16].try_into().unwrap()) as usize;
    let mut header = backup[..length].to_vec();
    let crc = u32::from_le_bytes(header[16..20].try_into().unwrap());
    header[16..20].fill(0);
    assert_eq!(crc32fast::hash(&header), crc);
    let entries = read(&disk, (DISK_SECTORS - 33) * SECTOR, 32 * SECTOR as usize);
    assert_eq!(&crc32fast::hash(&entries).to_le_bytes(), &backup[88..92]);
}

#[test]
fn rehearsal_preserves_protected_regions_and_refuses_corrupt_payload() {
    in_temp_dir(run);
}

fn in_temp_dir(run: fn(&Path)) {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let work = std::env::temp_dir().join(format!("sg-installer-test-{unique}"));
    fs::create_dir(&work).unwrap();

    let result = std::panic::catch_unwind(|| run(&work));
    fs::remove_dir_all(&work).unwrap();
    result.unwrap();
}

#[test]
fn armbian_grows_entry_three_and_preserves_the_loaders() {
    in_temp_dir(|work| {
        let target = work.join("Armbian eMMC image");
        let sectors = DISK_SECTORS + 8192;
        let disk = preinstalled_disk(&target, sectors);
        let old = env_image(b"bootcmd=run usbupd_boot\0usbupd_try=2\0\0");
        let mut entries = include_str!("../src/single-extlinux.env")
            .lines()
            .collect::<Vec<_>>()
            .join("\0")
            .into_bytes();
        entries.extend_from_slice(b"\0\0");
        let clean = env_image(&entries);
        disk.write_all_at(&old, ENV_OFFSET).unwrap();
        disk.write_all_at(b"DVKR identity", 7168 * SECTOR).unwrap();
        disk.write_all_at(b"loader", 16384 * SECTOR).unwrap();
        disk.write_all_at(b"trust", 24576 * SECTOR).unwrap();
        disk.write_all_at(b"old slot", (sectors - 1200) * SECTOR)
            .unwrap();

        let root = work.join("rootfs.ext4");
        File::create(&root)
            .unwrap()
            .set_len(16 * 1024 * 1024)
            .unwrap();
        let mkfs = sg_installer::tools::find("mkfs.ext4").unwrap();
        assert!(
            Command::new(mkfs)
                .args(["-q", "-F", "-b", "4096"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let original = fs::read(&root).unwrap();
        fs::write(work.join("u-boot-env-single-extlinux.bin"), &clean).unwrap();
        let manifest = format!(
            "format=1\nmode=single-full\nprofile=armbian\ntarget=full-disk\nfinal_env=single-extlinux\n\
             build_system=armbian\nbranch=current\ncommit=1234567\ndate=2026-12-20\nversion=test\n\
             min_emmc_sectors={DISK_SECTORS}\n\
             part.3=32768,end,0FC63DAF-8483-4772-8E79-3D69D8477DE4,534C4756-0000-4000-8001-000000000003,rootfs,\n\
             image.3=rootfs.ext4,{},{:x}\nenvironment=u-boot-env-single-extlinux.bin,32768,{:x}\n",
            original.len(),
            Sha256::digest(&original),
            Sha256::digest(&clean),
        );
        let installer = |verb| {
            Command::new(env!("CARGO_BIN_EXE_sg-installer"))
                .arg(verb)
                .arg(work)
                .arg(&target)
                .output()
                .unwrap()
        };
        fs::write(
            work.join("manifest"),
            manifest.replace("profile=armbian", "profile=shadow-slot-a"),
        )
        .unwrap();
        require(installer("simulate"), 1);
        assert_eq!(read(&disk, ENV_OFFSET, old.len()), old);
        fs::write(work.join("manifest"), manifest).unwrap();
        require(installer("plan"), 0);
        assert_eq!(read(&disk, ENV_OFFSET, old.len()), old);
        require(installer("simulate"), 0);

        let gpt =
            sg_installer::tools::checked("sfdisk", &["--json", target.to_str().unwrap()], None)
                .unwrap();
        let gpt: serde_json::Value = serde_json::from_slice(&gpt).unwrap();
        let partitions = gpt["partitiontable"]["partitions"].as_array().unwrap();
        assert_eq!(partitions.len(), 3);
        assert_eq!(partitions[2]["start"], 32_768);
        assert_eq!(partitions[2]["size"], sectors - 33 - 32_768);
        assert_eq!(read(&disk, ENV_OFFSET, clean.len()), clean);
        assert_eq!(read(&disk, 7168 * SECTOR, 13), b"DVKR identity");
        assert_eq!(read(&disk, 16384 * SECTOR, 6), b"loader");
        assert_eq!(read(&disk, 24576 * SECTOR, 5), b"trust");
        let installed = read(&disk, 32_768 * SECTOR + 1024, 1024);
        assert_eq!(installed[104..120], original[1128..1144]);
        let blocks = u32::from_le_bytes(installed[4..8].try_into().unwrap());
        assert_eq!(u64::from(blocks), (sectors - 33 - 32_768) / 8);
    });
}
