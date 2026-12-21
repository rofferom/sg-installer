use sg_installer::disk::Plan;
use sg_installer::manifest::{Payload, SECTOR};
use sg_installer::{RunError, media, open_regular, payload_summary, tools};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const HELP: &str = "\
Shadow Ghost USB installer

Usage:
  sg-installer verify   <payload-dir>
  sg-installer plan     <payload-dir> <emmc-image>
  sg-installer simulate <payload-dir> <emmc-image>
  sg-installer probe
  sg-installer deploy [-n]

verify    Check the manifest, images, and clean U-Boot environment.
plan      Check a regular-file eMMC image and print the deploy plan.
simulate  Apply the deploy plan in place to a disposable regular-file image.
probe     Discover and check the eMMC and USB payload on the board read-only.
deploy    Install from the booted deploy stick and log to sgusbdata.
          With -n, run and log preflight only.";

fn run() -> std::result::Result<(), RunError> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let command = args.first().and_then(|arg| arg.to_str());
    match (command, args.get(1..).unwrap_or_default()) {
        (Some("-h" | "--help"), []) => println!("{HELP}"),
        (Some("verify"), [dir]) => {
            let payload = Payload::verify(dir)?;
            print!("{}", payload_summary(&payload));
        }
        (Some("plan" | "simulate"), [dir, target]) => {
            let simulate = command == Some("simulate");
            let mut disk = open_regular(target, simulate)?;
            let lock = if simulate {
                disk.try_lock()
            } else {
                disk.try_lock_shared()
            };
            lock.map_err(|error| {
                RunError::refused(format!("cannot lock {}: {error}", target.display()))
            })?;
            let bytes = disk.metadata().map_err(Box::<dyn Error>::from)?.len();
            if !bytes.is_multiple_of(SECTOR) {
                return Err(RunError::refused(
                    "disk image is not a multiple of 512 bytes",
                ));
            }

            let mut payload = Payload::verify(dir)?;
            let disk_path = tools::fd_path(&disk);
            let plan = Plan::check(&mut disk, &disk_path, bytes / SECTOR, &payload, false)?;
            print!("{}", payload_summary(&payload));
            print!("{}", plan.summary(target));
            if simulate {
                plan.apply(&mut disk, &mut payload, None, &mut |message| {
                    println!("{message}")
                })?;
                println!("SIMULATION COMPLETE: installed system and final environment verified");
            } else {
                println!("PREFLIGHT COMPLETE: disk image untouched");
            }
        }
        (Some("probe"), []) => {
            media::run(media::Operation::Probe)?;
            println!("PREFLIGHT COMPLETE: eMMC untouched");
        }
        (Some("deploy"), []) => media::run(media::Operation::Deploy)?,
        (Some("deploy"), [flag]) if flag == Path::new("-n") => {
            media::run(media::Operation::DryRun)?
        }
        _ => {
            return Err(RunError::refused(format!("invalid arguments\n\n{HELP}")));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "sg-installer: {} / {}: {}",
                error.phase, error.step, error.cause
            );
            if error.code == 1 {
                eprintln!("Preflight refused. No installer changes were made to the boot data.");
            } else if matches!(error.code, 2 | 3) {
                if std::env::args_os()
                    .nth(1)
                    .is_some_and(|command| command == "simulate")
                {
                    eprintln!("The simulation image may be incomplete.");
                } else {
                    eprintln!("The eMMC may not boot. Run the deploy stick again.");
                }
            } else {
                eprintln!("Failed to save the dry-run log. See the serial output above.");
            }
            ExitCode::from(error.code)
        }
    }
}
