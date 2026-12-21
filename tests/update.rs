//! File-backed rehearsal of the SSH A/B updater. The slot devices, sysfs,
//! mountinfo and the environment device are regular files. The environment
//! switch uses the real libubootenv `fw_printenv`/`fw_setenv`: from the
//! standard directories, or from the directory in `SG_UPDATE_TEST_TOOLS`
//! (for example a Yocto `libubootenv-native` sysroot). Without them the
//! test is skipped.

use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const SECTOR: u64 = 512;
const ENV_OFFSET: u64 = 0x3f8000;
const ENV_SIZE: usize = 0x8000;
const LAYOUT: [(u8, u64, u64, &str, &str); 5] = [
    (3, 32_768, 229_376, "boot-1", "179:3"),
    (4, 262_144, 2_097_152, "rootfs-1", "179:4"),
    (5, 2_359_296, 229_376, "boot-2", "179:5"),
    (6, 2_588_672, 2_097_152, "rootfs-2", "179:6"),
    (7, 4_685_824, 2_097_152, "sgdata", "179:7"),
];

fn env_image(entries: &[u8]) -> Vec<u8> {
    let mut data = entries.to_vec();
    data.resize(ENV_SIZE - 4, 0xff);
    let mut bytes = crc32fast::hash(&data).to_le_bytes().to_vec();
    bytes.extend(data);
    bytes
}

fn env_vars(file: &Path) -> Vec<String> {
    let mut bytes = vec![0; ENV_SIZE];
    File::open(file)
        .unwrap()
        .read_exact_at(&mut bytes, ENV_OFFSET)
        .unwrap();
    assert_eq!(
        crc32fast::hash(&bytes[4..]).to_le_bytes(),
        bytes[..4],
        "environment CRC"
    );
    let end = bytes[4..].windows(2).position(|w| w == b"\0\0").unwrap();
    let mut vars: Vec<String> = bytes[4..4 + end]
        .split(|byte| *byte == 0)
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect();
    vars.sort();
    vars
}

fn read(path: &Path, offset: u64, size: usize) -> Vec<u8> {
    let mut buffer = vec![0; size];
    File::open(path)
        .unwrap()
        .read_exact_at(&mut buffer, offset)
        .unwrap();
    buffer
}

fn tools() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SG_UPDATE_TEST_TOOLS") {
        return Some(PathBuf::from(dir));
    }
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
        .iter()
        .map(PathBuf::from)
        .find(|dir| dir.join("fw_setenv").is_file() && dir.join("fw_printenv").is_file())
}

struct Board {
    work: PathBuf,
    tools: PathBuf,
}

impl Board {
    fn path(&self, name: &str) -> PathBuf {
        self.work.join(name)
    }

    fn sg_update(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_sg-update"))
            .args(args)
            .arg(self.path("payload"))
            .env("SG_TOOL_PATH", &self.tools)
            .env("SG_UPDATE_CMDLINE", self.path("cmdline"))
            .env("SG_UPDATE_SYSFS", self.path("sysfs"))
            .env("SG_UPDATE_DEV", self.path("dev"))
            .env("SG_UPDATE_ENVIRONMENT", self.path("dev/mmcblk1"))
            .env("SG_UPDATE_MOUNTINFO", self.path("mountinfo"))
            .env("SG_UPDATE_FW_CONFIG", self.path("fw_env.config"))
            .env("SG_UPDATE_LOG_DIR", self.path("log"))
            .env("SG_UPDATE_LOCK", self.path("sg-update.lock"))
            .output()
            .unwrap()
    }
}

fn require(output: Output, code: i32) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stdout}\n{stderr}");
    stdout + &stderr
}

fn build(work: &Path) -> (Vec<u8>, [u8; 96], u64) {
    // Payload, in the format the installer consumes.
    let payload = work.join("payload");
    fs::create_dir(&payload).unwrap();
    let boot_size = 8 * 1024 * 1024;
    let mut boot = vec![0; boot_size as usize];
    boot[..10].copy_from_slice(b"boot image");
    boot[54..62].copy_from_slice(b"FAT16   ");
    boot[510..512].copy_from_slice(&[0x55, 0xaa]);
    let mut root = [0; 96];
    root[..4].copy_from_slice(b"hsqs");
    root[90..].copy_from_slice(b"slot-b");
    let clean = env_image(
        b"bootcmd=run sg_bootcmd\0sg_cur=a\0sg_next=a\0sg_try=0\0sg_limit=3\0sg_bootcmd=echo fixture\0\0",
    );
    fs::write(payload.join("boot.vfat"), &boot).unwrap();
    fs::write(payload.join("rootfs.squashfs"), root).unwrap();
    fs::write(payload.join("u-boot-env-shadow-ab.bin"), &clean).unwrap();
    let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
    fs::write(
        payload.join("manifest"),
        include_str!("../examples/manifest")
            .replace("COMMIT", "0123456")
            .replace("BUILD_DATE", "2026-12-11")
            .replace("VERSION", "wrynose-slot-a-test")
            .replace("BOOT_BYTES", &boot_size.to_string())
            .replace("BOOT_SHA256", &digest(&boot))
            .replace("ROOT_BYTES", &root.len().to_string())
            .replace("ROOT_SHA256", &digest(&root))
            .replace("ENV_SHA256", &digest(&clean)),
    )
    .unwrap();

    // The running slot-A system, as sysfs, /dev and procfs show it.
    let dev = work.join("dev");
    fs::create_dir(&dev).unwrap();
    for (number, start, sectors, name, majmin) in LAYOUT {
        let sysfs = work.join(format!("sysfs/mmcblk1p{number}"));
        fs::create_dir_all(&sysfs).unwrap();
        fs::write(sysfs.join("start"), format!("{start}\n")).unwrap();
        fs::write(sysfs.join("size"), format!("{sectors}\n")).unwrap();
        fs::write(sysfs.join("dev"), format!("{majmin}\n")).unwrap();
        fs::write(
            sysfs.join("uevent"),
            format!(
                "MAJOR=179\nMINOR={number}\nDEVNAME=mmcblk1p{number}\nDEVTYPE=partition\n\
                 PARTN={number}\nPARTNAME={name}\nPARTUUID=534c4756-0000-4000-8001-{number:012}\n"
            ),
        )
        .unwrap();
        let part = File::create(dev.join(format!("mmcblk1p{number}"))).unwrap();
        part.set_len(sectors * SECTOR).unwrap();
        part.write_all_at(b"old slot data", 0).unwrap();
        part.write_all_at(b"old boot tail", boot_size).unwrap();
    }
    let steady = env_image(
        b"bootcmd=run sg_bootcmd\0sg_cur=a\0sg_next=a\0sg_try=0\0sg_limit=3\0sg_failed=b\0sg_bootcmd=echo fixture\0\0",
    );
    let disk = File::create(dev.join("mmcblk1")).unwrap();
    disk.set_len(ENV_OFFSET + ENV_SIZE as u64).unwrap();
    disk.write_all_at(&steady, ENV_OFFSET).unwrap();
    fs::write(
        work.join("fw_env.config"),
        format!(
            "{} {ENV_OFFSET:#x} {ENV_SIZE:#x}\n",
            dev.join("mmcblk1").display()
        ),
    )
    .unwrap();
    fs::write(
        work.join("cmdline"),
        "root=/dev/mmcblk1p4 rootfstype=squashfs ro sg_slot=a\n",
    )
    .unwrap();
    fs::write(
        work.join("mountinfo"),
        "21 1 179:4 / / ro,relatime - squashfs /dev/root ro\n\
         30 21 179:7 / /var/lib rw,noatime - ext4 /dev/mmcblk1p7 rw\n",
    )
    .unwrap();
    (boot, root, boot_size)
}

fn run(board: &Board) {
    let (boot, root, boot_size) = build(&board.work);
    let p5 = board.path("dev/mmcblk1p5");
    let p6 = board.path("dev/mmcblk1p6");
    let env = board.path("dev/mmcblk1");
    let steady = env_vars(&env);
    let untouched = || {
        assert_eq!(read(&p5, 0, 13), b"old slot data");
        assert_eq!(read(&p6, 0, 13), b"old slot data");
        assert_eq!(env_vars(&env), steady);
    };

    // A mounted target slot is refused.
    let mountinfo = fs::read_to_string(board.path("mountinfo")).unwrap();
    fs::write(
        board.path("mountinfo"),
        format!("{mountinfo}40 21 179:6 / /mnt ro - squashfs /dev/mmcblk1p6 ro\n"),
    )
    .unwrap();
    let out = require(board.sg_update(&[]), 1);
    assert!(out.contains("mmcblk1p6 is mounted"), "{out}");
    fs::write(board.path("mountinfo"), &mountinfo).unwrap();
    untouched();

    // A corrupt payload is refused before any write.
    let mut corrupt = root;
    corrupt[95] ^= 1;
    fs::write(board.path("payload/rootfs.squashfs"), corrupt).unwrap();
    let out = require(board.sg_update(&[]), 1);
    assert!(out.contains("rootfs.squashfs SHA-256 mismatch"), "{out}");
    fs::write(board.path("payload/rootfs.squashfs"), root).unwrap();
    untouched();

    // The preflight prints the plan and writes nothing.
    let out = require(board.sg_update(&["-n"]), 0);
    assert!(out.contains("updating slot b"), "{out}");
    assert!(out.contains("PREFLIGHT COMPLETE"), "{out}");
    untouched();

    // The update writes slot B and switches to a trial of it.
    let out = require(board.sg_update(&[]), 0);
    assert!(out.contains("UPDATE COMPLETE"), "{out}");
    let mut written = Vec::new();
    File::open(&p5)
        .unwrap()
        .take(boot_size)
        .read_to_end(&mut written)
        .unwrap();
    assert!(written == boot, "boot image on entry 5");
    assert_eq!(read(&p5, boot_size, 13), [0; 13], "boot tail zeroed");
    assert_eq!(read(&p6, 0, root.len()), root);
    for untouched_entry in ["mmcblk1p3", "mmcblk1p4", "mmcblk1p7"] {
        assert_eq!(
            read(&board.path(&format!("dev/{untouched_entry}")), 0, 13),
            b"old slot data"
        );
    }
    let switched = env_vars(&env);
    let mut expected: Vec<String> = steady
        .iter()
        .filter(|var| !var.starts_with("sg_next=") && !var.starts_with("sg_failed="))
        .cloned()
        .chain(["sg_next=b".to_owned()])
        .collect();
    expected.sort();
    assert_eq!(switched, expected);
    let log = fs::read_to_string(board.path("log/last.log")).unwrap();
    assert!(log.contains("UPDATE COMPLETE"), "{log}");

    // While the trial is pending, a second update is refused.
    let out = require(board.sg_update(&[]), 1);
    assert!(out.contains("a trial boot is pending"), "{out}");
    assert_eq!(env_vars(&env), switched);
}

#[test]
fn update_writes_the_inactive_slot_and_switches_to_a_trial() {
    let Some(tools) = tools() else {
        eprintln!("skipped: no fw_setenv; set SG_UPDATE_TEST_TOOLS to a libubootenv bin directory");
        return;
    };
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let work = std::env::temp_dir().join(format!("sg-update-test-{unique}"));
    fs::create_dir(&work).unwrap();
    let board = Board { work, tools };
    let result = std::panic::catch_unwind(|| run(&board));
    fs::remove_dir_all(&board.work).unwrap();
    result.unwrap();
}
