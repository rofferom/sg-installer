//! SSH A/B updater.
//!
//! Runs on a deployed box from the system it updates. It writes and verifies
//! the inactive slot from a pushed payload, then switches the U-Boot
//! environment to a trial boot of that slot with the batch. The
//! running slot, the loaders, `sgdata` and the identity are never written.
//! `shadow-ghost-boot-ok` makes the new slot current once it is up; without
//! that, U-Boot rolls back after `sg_limit` attempts.
//!
//! Test overrides, all unset on the box: `SG_UPDATE_CMDLINE`,
//! `SG_UPDATE_SYSFS` (stands for `/sys/class/block`), `SG_UPDATE_DEV`
//! (stands for `/dev`; slot devices may then be regular files),
//! `SG_UPDATE_ENVIRONMENT` (the device holding the environment region),
//! `SG_UPDATE_MOUNTINFO`, `SG_UPDATE_FW_CONFIG`, `SG_UPDATE_LOG_DIR` and
//! `SG_UPDATE_LOCK`.

use crate::disk::{drop_cache, write_image};
use crate::manifest::{Partition, Payload, SECTOR};
use crate::{Result, RunError, media, payload_summary, tools, uboot};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The eMMC user area as the shadow-ab environment names it.
const DISK: &str = "mmcblk1";
const LOG_FILE: &str = "last.log";

pub struct Options {
    pub payload: PathBuf,
    pub dry_run: bool,
    pub reboot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "a" => Some(Self::A),
            "b" => Some(Self::B),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }

    /// GPT entry numbers of the slot's boot FAT and root.
    pub fn entries(self) -> (u8, u8) {
        match self {
            Self::A => (3, 4),
            Self::B => (5, 6),
        }
    }
}

struct Paths {
    cmdline: PathBuf,
    sysfs: PathBuf,
    dev: PathBuf,
    environment: PathBuf,
    mountinfo: PathBuf,
    fw_config: Option<OsString>,
    log_dir: PathBuf,
    lock: PathBuf,
    /// Only under test: slot devices are regular files.
    files: bool,
}

impl Paths {
    fn from_env() -> Self {
        let path = |name, default| {
            std::env::var_os(name).map_or_else(|| PathBuf::from(default), PathBuf::from)
        };
        Self {
            cmdline: path("SG_UPDATE_CMDLINE", "/proc/cmdline"),
            sysfs: path("SG_UPDATE_SYSFS", "/sys/class/block"),
            dev: path("SG_UPDATE_DEV", "/dev"),
            environment: path("SG_UPDATE_ENVIRONMENT", "/dev/mmcblk1"),
            mountinfo: path("SG_UPDATE_MOUNTINFO", "/proc/self/mountinfo"),
            fw_config: std::env::var_os("SG_UPDATE_FW_CONFIG"),
            log_dir: path("SG_UPDATE_LOG_DIR", "/var/lib/sg-update"),
            lock: path("SG_UPDATE_LOCK", "/run/lock/sg-update.lock"),
            files: std::env::var_os("SG_UPDATE_DEV").is_some(),
        }
    }

    fn partition(&self, number: u8) -> String {
        format!("{DISK}p{number}")
    }

    fn fw_args<'a>(&'a self, args: &[&'a str]) -> Result<Vec<&'a str>> {
        let mut all = Vec::new();
        if let Some(config) = &self.fw_config {
            all.push("-c");
            all.push(config.to_str().ok_or("SG_UPDATE_FW_CONFIG is not UTF-8")?);
        }
        all.extend_from_slice(args);
        Ok(all)
    }
}

/// The running slot, from `sg_slot=` cross-checked with `root=`.
pub fn running_slot(cmdline: &str) -> Result<Slot> {
    let mut slot = None;
    let mut root = None;
    for arg in cmdline.split_whitespace() {
        if let Some(value) = arg.strip_prefix("sg_slot=") {
            slot = Some(value);
        } else if let Some(value) = arg.strip_prefix("root=") {
            root = Some(value);
        }
    }
    let slot =
        slot.ok_or("not started by the shadow-ab environment: no sg_slot= on the command line")?;
    let slot = Slot::parse(slot).ok_or_else(|| format!("unknown slot sg_slot={slot}"))?;
    let expected = format!("/dev/{DISK}p{}", slot.entries().1);
    if root != Some(expected.as_str()) {
        return Err(format!(
            "sg_slot={} but root={}, expected {expected}",
            slot.name(),
            root.unwrap_or("(none)")
        )
        .into());
    }
    Ok(slot)
}

/// Refuse unless the box is in the steady state on the running slot:
/// `sg_cur` = `sg_next` = running.
pub fn check_state(vars: &BTreeMap<String, String>, running: Slot) -> Result<()> {
    let get = |name: &str| {
        vars.get(name)
            .map(String::as_str)
            .ok_or_else(|| format!("the U-Boot environment has no {name}"))
    };
    let (cur, next) = (get("sg_cur")?, get("sg_next")?);
    if cur != next {
        return Err(format!(
            "a trial boot is pending (sg_cur={cur}, sg_next={next}); boot it or let it roll back first"
        )
        .into());
    }
    if cur != running.name() {
        return Err(format!(
            "running slot {} is not the current slot {cur}: a rescue boot, not updated",
            running.name()
        )
        .into());
    }
    Ok(())
}

/// The switch, as a libubootenv script: an empty value deletes.
pub fn switch_batch(target: Slot) -> String {
    format!("sg_next={}\nsg_try=0\nsg_failed=\n", target.name())
}

/// After the switch, only `sg_next`, `sg_try` and `sg_failed` may differ.
pub fn check_switched(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    target: Slot,
) -> Result<()> {
    let switched = ["sg_next", "sg_try", "sg_failed"];
    if after.get("sg_next").map(String::as_str) != Some(target.name())
        || after.get("sg_try").map(String::as_str) != Some("0")
        || after.contains_key("sg_failed")
    {
        return Err("the environment does not hold the trial switch".into());
    }
    for name in before.keys().chain(after.keys()) {
        if !switched.contains(&name.as_str()) && before.get(name) != after.get(name) {
            return Err(format!("the switch changed {name}").into());
        }
    }
    Ok(())
}

fn read_trimmed(path: &Path) -> Result<String> {
    Ok(fs::read_to_string(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .trim()
        .to_owned())
}

fn uevent(path: &Path) -> Result<BTreeMap<String, String>> {
    Ok(fs::read_to_string(path.join("uevent"))?
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect())
}

/// Every GPT entry 3–7 on the eMMC matches the payload's layout. Read from
/// sysfs: the A/B image has no sfdisk.
fn check_layout(paths: &Paths, partitions: &[Partition]) -> Result<()> {
    for part in partitions {
        let sysfs = paths.sysfs.join(paths.partition(part.number));
        let event = uevent(&sysfs)?;
        let start: u64 = read_trimmed(&sysfs.join("start"))?.parse()?;
        let sectors: u64 = read_trimmed(&sysfs.join("size"))?.parse()?;
        let uuid = event.get("PARTUUID").map(String::as_str).unwrap_or("");
        let name = event.get("PARTNAME").map(String::as_str).unwrap_or("");
        if start != part.start
            || sectors != part.sectors
            || !uuid.eq_ignore_ascii_case(&part.uuid)
            || name != part.name
        {
            return Err(format!(
                "GPT entry {} is LBA {start} + {sectors} ({uuid}, {name}), expected LBA {} + {} ({}, {})",
                part.number, part.start, part.sectors, part.uuid, part.name
            )
            .into());
        }
    }
    Ok(())
}

fn ensure_unmounted(paths: &Paths, number: u8) -> Result<()> {
    let name = paths.partition(number);
    let dev = read_trimmed(&paths.sysfs.join(&name).join("dev"))?;
    let mountinfo = fs::read_to_string(&paths.mountinfo)?;
    if mountinfo
        .lines()
        .any(|line| line.split_whitespace().nth(2) == Some(dev.as_str()))
    {
        return Err(format!("{name} is mounted").into());
    }
    Ok(())
}

fn open_target(paths: &Paths, number: u8) -> Result<File> {
    let name = paths.partition(number);
    let path = paths.dev.join(&name);
    // O_EXCL on a block device takes an exclusive claim, refused while the
    // partition is mounted or claimed by anyone else.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_EXCL)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let metadata = file.metadata()?;
    if paths.files && metadata.is_file() {
        return Ok(file);
    }
    let dev = read_trimmed(&paths.sysfs.join(&name).join("dev"))?;
    let rdev = format!(
        "{}:{}",
        libc::major(metadata.rdev()),
        libc::minor(metadata.rdev())
    );
    if !metadata.file_type().is_block_device() || rdev != dev {
        return Err(format!("{} is not the block device {dev}", path.display()).into());
    }
    Ok(file)
}

fn read_environment(paths: &Paths) -> Result<BTreeMap<String, String>> {
    let mut device = File::open(&paths.environment)
        .map_err(|error| format!("{}: {error}", paths.environment.display()))?;
    // Read what is on the eMMC, not pages cached before fw_setenv wrote it.
    drop_cache(&device, uboot::OFFSET, uboot::SIZE as u64)?;
    device.seek(SeekFrom::Start(uboot::OFFSET))?;
    let mut bytes = vec![0; uboot::SIZE];
    device.read_exact(&mut bytes)?;
    uboot::parse(&bytes)
}

/// fw_printenv reads the same region as this program.
fn check_fw_tools(paths: &Paths, vars: &BTreeMap<String, String>) -> Result<()> {
    tools::find("fw_setenv")?;
    let output = tools::run("fw_printenv", &paths.fw_args(&["-n", "sg_cur"])?, None)?;
    tools::check_status("fw_printenv", &output)?;
    let value = String::from_utf8_lossy(&output.stdout);
    if !output.stderr.is_empty() || Some(value.trim()) != vars.get("sg_cur").map(String::as_str) {
        return Err("fw_printenv does not read the environment region this updater reads".into());
    }
    Ok(())
}

fn lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.try_lock()
        .map_err(|_| format!("another sg-update holds {}", path.display()))?;
    Ok(file)
}

fn partition(partitions: &[Partition], number: u8) -> Result<&Partition> {
    partitions
        .iter()
        .find(|part| part.number == number)
        .ok_or_else(|| format!("the payload layout has no entry {number}").into())
}

fn update(
    paths: &Paths,
    options: &Options,
    log: &mut dyn FnMut(&str),
) -> std::result::Result<(), RunError> {
    let _lock = RunError::check("take the update lock", lock(&paths.lock))?;
    if options.reboot {
        RunError::check("find systemctl", tools::find("systemctl").map(drop))?;
    }

    let cmdline = RunError::check("read the kernel command line", read_trimmed(&paths.cmdline))?;
    let running = RunError::check("find the running slot", running_slot(&cmdline))?;
    let target = running.other();
    let before = RunError::check("read the U-Boot environment", read_environment(paths))?;
    RunError::check("check the A/B state", check_state(&before, running))?;
    RunError::check(
        "check the environment tools",
        check_fw_tools(paths, &before),
    )?;
    log(&format!(
        "Running slot {}, steady; updating slot {}",
        running.name(),
        target.name()
    ));

    let mut payload = RunError::check(
        "verify payload manifest and images",
        Payload::verify(&options.payload),
    )?;
    log(payload_summary(&payload).trim_end());
    RunError::check(
        "check the eMMC layout",
        check_layout(paths, &payload.partitions),
    )?;
    let crate::manifest::System::ShadowSlots { boot: payload_boot } = &mut payload.system else {
        return Err(RunError::refused(
            "SSH update requires a shadow-slot-a payload",
        ));
    };
    let (boot_number, root_number) = target.entries();
    let boot_part = RunError::check("plan", partition(&payload.partitions, boot_number))?;
    let boot_tail = boot_part.sectors * SECTOR - payload_boot.size;
    let mut devices = Vec::new();
    for number in [boot_number, root_number] {
        RunError::check(
            "check the target slot is unused",
            ensure_unmounted(paths, number),
        )?;
        devices.push(RunError::check(
            "open the target slot",
            open_target(paths, number),
        )?);
    }
    let (boot_name, root_name) = (paths.partition(boot_number), paths.partition(root_number));
    log(&format!(
        "Plan: boot.vfat to {boot_name} (zero the {boot_tail}-byte tail), rootfs.squashfs to \
         {root_name}, then {}",
        switch_batch(target).trim_end().replace('\n', " ")
    ));
    if options.dry_run {
        return Ok(());
    }

    let [mut boot, mut root] = <[File; 2]>::try_from(devices)
        .map_err(|_| RunError::refused("expected two slot devices"))?;
    write_image(&mut boot, payload_boot, 0, boot_tail, &boot_name, log)?;
    write_image(&mut root, &mut payload.root, 0, 0, &root_name, log)?;
    drop((boot, root));

    log(&format!(
        "Switching U-Boot to a trial boot of slot {}",
        target.name()
    ));
    let batch = switch_batch(target);
    RunError::write(
        "switch the U-Boot environment",
        paths
            .fw_args(&["-s", "-"])
            .and_then(|args| tools::checked("fw_setenv", &args, Some(batch.as_bytes())))
            .map(drop),
    )?;
    let after = RunError::verify("read back the U-Boot environment", read_environment(paths))?;
    RunError::verify(
        "read back the U-Boot environment",
        check_switched(&before, &after, target),
    )?;
    log(&format!(
        "Slot {} is on trial: the next boot starts it, and it becomes current once \
         shadow-ghost-boot-ok acknowledges it (sg_limit {})",
        target.name(),
        before.get("sg_limit").map_or("?", String::as_str)
    ));
    Ok(())
}

fn save_log(dir: &Path, report: &str) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    media::save_report(dir, LOG_FILE, report)
}

pub fn run(options: &Options) -> std::result::Result<(), RunError> {
    let paths = Paths::from_env();
    let mut report = String::new();
    let result = update(&paths, options, &mut |message| {
        println!("{message}");
        report.push_str(message);
        report.push('\n');
    });
    let outcome = match &result {
        Ok(()) if options.dry_run => "PREFLIGHT COMPLETE: nothing written".to_owned(),
        Ok(()) => "UPDATE COMPLETE: inactive slot written, verified and on trial".to_owned(),
        Err(error) => format!(
            "{}: {} / {}: {}",
            if error.code == 1 { "REFUSED" } else { "FAILED" },
            error.phase,
            error.step,
            error.cause
        ),
    };
    if result.is_ok() {
        println!("{outcome}");
    }
    report.push_str(&outcome);
    report.push('\n');
    if let Err(error) = save_log(&paths.log_dir, &report) {
        eprintln!(
            "sg-update: could not save {}: {error}",
            paths.log_dir.join(LOG_FILE).display()
        );
    }

    if result.is_ok() && options.reboot && !options.dry_run {
        println!("Rebooting");
        if let Err(error) = tools::checked("systemctl", &["reboot"], None) {
            // The switch is committed; only the reboot is missing.
            eprintln!("sg-update: reboot failed: {error}. Reboot to start the trial.");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn running_slot_needs_matching_root() {
        let a = "root=/dev/mmcblk1p4 ro sg_slot=a";
        assert_eq!(running_slot(a).unwrap(), Slot::A);
        assert_eq!(
            running_slot("sg_slot=b root=/dev/mmcblk1p6").unwrap(),
            Slot::B
        );
        assert!(running_slot("root=/dev/mmcblk1p6 sg_slot=a").is_err());
        assert!(running_slot("root=/dev/mmcblk1p4").is_err());
        assert!(running_slot("root=/dev/mmcblk1p4 sg_slot=c").is_err());
    }

    #[test]
    fn only_the_steady_running_slot_is_updated() {
        let steady = vars(&[("sg_cur", "a"), ("sg_next", "a")]);
        assert!(check_state(&steady, Slot::A).is_ok());
        assert!(check_state(&steady, Slot::B).is_err(), "rescue boot");
        let trial = vars(&[("sg_cur", "a"), ("sg_next", "b")]);
        assert!(
            check_state(&trial, Slot::B).is_err(),
            "unacknowledged trial"
        );
        assert!(check_state(&trial, Slot::A).is_err(), "pending trial");
        assert!(check_state(&vars(&[("sg_cur", "a")]), Slot::A).is_err());
    }

    #[test]
    fn switch_touches_only_the_trial_variables() {
        assert_eq!(switch_batch(Slot::B), "sg_next=b\nsg_try=0\nsg_failed=\n");
        let before = vars(&[
            ("sg_cur", "a"),
            ("sg_next", "a"),
            ("sg_try", "0"),
            ("sg_failed", "b"),
            ("sg_limit", "3"),
        ]);
        let after = vars(&[
            ("sg_cur", "a"),
            ("sg_next", "b"),
            ("sg_try", "0"),
            ("sg_limit", "3"),
        ]);
        assert!(check_switched(&before, &after, Slot::B).is_ok());
        assert!(check_switched(&before, &after, Slot::A).is_err());
        let mut changed = after.clone();
        changed.insert("sg_limit".into(), "9".into());
        assert!(check_switched(&before, &changed, Slot::B).is_err());
        let mut kept = after;
        kept.insert("sg_failed".into(), "b".into());
        assert!(check_switched(&before, &kept, Slot::B).is_err());
    }
}
