use crate::{Result, RunError, disk::Plan, manifest::Payload, tools};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

#[derive(PartialEq, Eq)]
pub enum Operation {
    Probe,
    DryRun,
    Deploy,
}

pub fn run(operation: Operation) -> std::result::Result<(), RunError> {
    RunError::check("initialize USB and tools", prepare(&operation))?;
    let _deploy_lock = if operation == Operation::Deploy {
        Some(RunError::check(
            "lock deployment",
            (|| {
                let lock = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open("/run/lock/sg-installer.lock")?;
                lock.try_lock()?;
                Ok(lock)
            })(),
        )?)
    } else {
        None
    };
    let deadline = Instant::now() + WAIT;
    let stick = RunError::check(
        "find the payload USB",
        wait_for_device(deadline, "USB partition 3 named payload", |path| {
            if partition_number(path)? == Some(3) && is_usb(path) {
                return has_partition_label(path, "payload", None);
            }
            Ok(false)
        })
        .and_then(|path| Ok(path.canonicalize()?)),
    )?;

    let mut report = String::new();
    let result = install(&operation, &stick, deadline, &mut |message| {
        if operation != Operation::DryRun {
            println!("{message}");
        }
        report.push_str(message);
        report.push('\n');
    });

    let (filename, success) = match operation {
        Operation::Probe => return result,
        Operation::DryRun => (
            "sg-installer-dry-run.log",
            "DRY RUN COMPLETE: eMMC untouched",
        ),
        Operation::Deploy => (
            "sg-installer-deploy.log",
            "DEPLOY COMPLETE: installed system and final environment verified",
        ),
    };
    if let Err(error) = &result {
        let outcome = if error.code == 1 { "REFUSED" } else { "FAILED" };
        report.push_str(&format!(
            "{outcome}: {} / {}: {}\n",
            error.phase, error.step, error.cause
        ));
    } else {
        report.push_str(success);
        report.push('\n');
    }

    if operation == Operation::DryRun {
        print!("{report}");
        RunError::report(record(&stick, filename, &report))?;
    } else {
        if result.is_ok() {
            println!("{success}");
        }
        if let Err(error) = record(&stick, filename, &report) {
            // The USB report does not determine the eMMC install result.
            eprintln!("sg-installer: could not save {filename}: {error}");
        }
    }
    result
}

fn prepare(operation: &Operation) -> Result<()> {
    for tool in ["blkid", "mount", "umount"] {
        tools::find(tool)?;
    }
    if *operation == Operation::Deploy {
        let cmdline = fs::read_to_string("/proc/cmdline")?;
        if !cmdline
            .split_whitespace()
            .any(|arg| arg == "sg_installer=deploy")
            || cmdline
                .split_whitespace()
                .any(|arg| arg == "sg_installer=dry-run")
        {
            return Err("deploy requires the deploy-stick kernel command line".into());
        }
    }
    if !Path::new("/sys/module/usb_storage").exists() {
        tools::checked("modprobe", &["usb-storage"], None)?;
    }
    Ok(())
}

fn open_emmc(sysfs: &Path, deploy: bool) -> Result<(PathBuf, File, u64)> {
    if fs::read_to_string(sysfs.join("queue/logical_block_size"))?.trim() != "512" {
        return Err("eMMC must use 512-byte logical sectors".into());
    }
    let sectors = fs::read_to_string(sysfs.join("size"))?.trim().parse()?;
    let emmc_path = device_node(sysfs)?;
    if emmc_path != Path::new("/dev/mmcblk1") {
        return Err(format!(
            "boot environment expects /dev/mmcblk1, found {}",
            emmc_path.display()
        )
        .into());
    }
    let flags = libc::O_NOFOLLOW | if deploy { libc::O_EXCL } else { 0 };
    let emmc = OpenOptions::new()
        .read(true)
        .write(deploy)
        .custom_flags(flags)
        .open(&emmc_path)?;
    if !matches_sysfs(&emmc.metadata()?, sysfs)? {
        return Err("eMMC node changed during discovery".into());
    }
    Ok((emmc_path, emmc, sectors))
}

fn install(
    operation: &Operation,
    stick: &Path,
    deadline: Instant,
    log: &mut dyn FnMut(&str),
) -> std::result::Result<(), RunError> {
    let emmc_sysfs = RunError::check(
        "find the eMMC",
        wait_for_device(deadline, "MMC user-area device", |path| {
            let mmc = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.strip_prefix("mmcblk").is_some_and(|digits| {
                        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
                    })
                });
            Ok(mmc
                && fs::read_to_string(path.join("device/type"))
                    .is_ok_and(|kind| kind.trim() == "MMC"))
        }),
    )?;
    let (emmc_path, mut emmc, sectors) = RunError::check(
        "open the eMMC",
        open_emmc(&emmc_sysfs, *operation == Operation::Deploy),
    )?;
    let stick = RunError::check(
        "mount the USB payload",
        device_node(stick).and_then(|path| Mounted::mount(&path, "ro,noload,nodev,nosuid,noexec")),
    )?;
    let result = (|| {
        let mut payload = RunError::check(
            "verify payload manifest and images",
            Payload::verify(&stick.dir),
        )?;
        log(crate::payload_summary(&payload).trim_end());
        let plan = RunError::check(
            "verify board and GPT plan",
            Plan::check(&mut emmc, &emmc_path, sectors, &payload, true),
        )?;
        log(plan.summary(&emmc_path).trim_end());
        if *operation != Operation::Probe {
            RunError::check("check discard support", check_discard(&emmc_sysfs))?;
            RunError::check("check U-Boot environment tools", check_fw_env())?;
        }
        if *operation == Operation::Deploy {
            plan.apply(&mut emmc, &mut payload, Some(&emmc_path), log)?;
        }
        Ok(())
    })();
    let unmount = stick.unmount();
    if *operation == Operation::Deploy && result.is_ok() {
        RunError::verify("unmount verified payload", unmount)?;
        return Ok(());
    }
    result.and(RunError::check("unmount the USB payload", unmount))
}

fn check_fw_env() -> Result<()> {
    tools::find("fw_setenv")?;
    let output = tools::run("fw_printenv", &["-n", "bootcmd"], None)?;
    tools::check_status("fw_printenv", &output)?;
    if !output.stderr.is_empty() || output.stdout.iter().all(u8::is_ascii_whitespace) {
        return Err("fw_printenv did not read a valid bootcmd".into());
    }
    Ok(())
}

fn check_discard(emmc: &Path) -> Result<()> {
    tools::find("blkdiscard")?;
    let bytes = fs::read_to_string(emmc.join("queue/discard_max_bytes"))?;
    if bytes.trim().parse::<u64>()? == 0 {
        return Err("eMMC discard is unavailable".into());
    }
    Ok(())
}

fn record(stick_payload: &Path, filename: &str, report: &str) -> Result<()> {
    let stick_disk = stick_payload
        .parent()
        .ok_or("USB payload has no parent disk")?;
    for entry in fs::read_dir(stick_disk)? {
        let partition = entry?.path();
        if partition_number(&partition)? == Some(4)
            && has_partition_label(&partition, "sgusbdata", Some("ext4"))?
        {
            let device = device_node(&partition)?;
            let disk = Mounted::mount(&device, "rw,nodev,nosuid,noexec")?;
            let result = save_report(&disk.dir, filename, report);
            let unmount = disk.unmount();
            result.and(unmount)?;
            println!("Saved report to sgusbdata:/{filename}");
            return Ok(());
        }
    }
    Err("expected ext4 partition 4 named sgusbdata on the payload stick".into())
}

pub fn save_report(dir: &Path, filename: &str, report: &str) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let tmp = dir.join(format!(
        ".sg-installer-{}-{}.tmp",
        std::process::id(),
        now.as_nanos()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(report.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, dir.join(filename))?;
        File::open(dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn wait_for_device(
    deadline: Instant,
    description: &str,
    matches: impl Fn(&Path) -> Result<bool>,
) -> Result<PathBuf> {
    loop {
        let mut device = None;
        for entry in fs::read_dir("/sys/class/block")? {
            let path = entry?.path();
            if matches(&path)? && device.replace(path).is_some() {
                return Err(format!("multiple candidates for {description}").into());
            }
        }
        if let Some(device) = device {
            return Ok(device);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {description}").into());
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn partition_number(sysfs: &Path) -> Result<Option<u32>> {
    match fs::read_to_string(sysfs.join("partition")) {
        Ok(value) => Ok(Some(value.trim().parse()?)),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn is_usb(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|device| {
        device.ancestors().any(|ancestor| {
            fs::read_link(ancestor.join("subsystem"))
                .is_ok_and(|subsystem| subsystem.ends_with("usb"))
        })
    })
}

pub(crate) fn device_node(sysfs: &Path) -> Result<PathBuf> {
    let path = Path::new("/dev").join(sysfs.file_name().ok_or("missing device name")?);
    if !matches_sysfs(&path.metadata()?, sysfs)? {
        return Err(format!("{} does not match {}", path.display(), sysfs.display()).into());
    }
    Ok(path)
}

fn matches_sysfs(metadata: &fs::Metadata, sysfs: &Path) -> Result<bool> {
    let identifier = format!(
        "{}:{}",
        libc::major(metadata.rdev()),
        libc::minor(metadata.rdev())
    );
    let expected = fs::read_to_string(sysfs.join("dev"))?;
    Ok(metadata.file_type().is_block_device() && identifier == expected.trim())
}

fn has_partition_label(sysfs: &Path, label: &str, filesystem: Option<&str>) -> Result<bool> {
    let path = match device_node(sysfs) {
        Ok(path) => path,
        // The sysfs entry can appear before devtmpfs has published the node.
        Err(err)
            if err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err),
    };
    let output = tools::run(
        "blkid",
        &["-p", "-o", "export", "--", tools::text_path(&path)?],
        None,
    )?;
    if output.status.code() == Some(2) {
        return Ok(false);
    }
    tools::check_status("blkid", &output)?;
    let stdout = std::str::from_utf8(&output.stdout)?;
    let value = |key| {
        stdout.lines().find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name == key).then_some(value)
        })
    };
    Ok(value("PART_ENTRY_NAME") == Some(label)
        && value("PART_ENTRY_SCHEME") == Some("gpt")
        && filesystem.is_none_or(|kind| value("TYPE") == Some(kind)))
}

struct Mounted {
    dir: PathBuf,
}

impl Mounted {
    fn mount(device: &Path, options: &str) -> Result<Self> {
        let name = device.file_name().ok_or("missing mount device name")?;
        let dir = std::env::temp_dir().join(format!(
            "sg-installer-{}-{}",
            std::process::id(),
            name.to_string_lossy()
        ));
        let target = tools::text_path(&dir)?;
        let device = tools::text_path(device)?;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let result = tools::checked(
            "mount",
            &["-t", "ext4", "-o", options, "--", device, target],
            None,
        );
        if let Err(error) = result {
            let _ = fs::remove_dir(&dir);
            return Err(error);
        }
        Ok(Self { dir })
    }

    fn unmount(self) -> Result<()> {
        tools::checked("umount", &["--", tools::text_path(&self.dir)?], None)?;
        fs::remove_dir(self.dir)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deploy_and_dry_run_reports_replace_only_their_own_log() {
        let dir = std::env::temp_dir().join(format!("sgusbdata-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let dry_run = "sg-installer-dry-run.log";
        let deploy = "sg-installer-deploy.log";
        let result = (|| {
            save_report(&dir, dry_run, "DRY RUN COMPLETE\n")?;
            save_report(&dir, deploy, "DEPLOY COMPLETE\n")?;
            save_report(&dir, deploy, "FAILED: image verification\n")?;
            assert_eq!(fs::read_to_string(dir.join(dry_run))?, "DRY RUN COMPLETE\n");
            assert_eq!(
                fs::read_to_string(dir.join(deploy))?,
                "FAILED: image verification\n"
            );
            assert_eq!(fs::read_dir(&dir)?.count(), 2);
            Ok::<_, Box<dyn std::error::Error>>(())
        })();
        fs::remove_dir_all(&dir).unwrap();
        result.unwrap();
    }
}
