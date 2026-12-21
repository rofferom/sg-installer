use sg_installer::update::{self, Options};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
Shadow Ghost SSH A/B updater (Wrynose)

Usage:
  sg-update [-n] [--reboot] <payload-dir>

Writes boot.vfat and rootfs.squashfs of a verified ab-full payload to the
inactive slot of the running system, reads both back, then switches U-Boot
to a trial boot of that slot. shadow-ghost-boot-ok makes it current once it
is up; otherwise U-Boot rolls back. The running slot and sgdata are kept.

  -n        Check everything and print the plan; write nothing.
  --reboot  Reboot once the switch is verified.

Exit status: 0 success, 1 refused (nothing written), 2 write failed,
3 verification failed. Log: /var/lib/sg-update/last.log.";

fn main() -> ExitCode {
    let mut dry_run = false;
    let mut reboot = false;
    let mut payloads = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{HELP}");
                return ExitCode::SUCCESS;
            }
            Some("-n") => dry_run = true,
            Some("--reboot") => reboot = true,
            Some(flag) if flag.starts_with('-') => {
                eprintln!("sg-update: unknown option {flag}\n\n{HELP}");
                return ExitCode::from(1);
            }
            _ => payloads.push(PathBuf::from(arg)),
        }
    }
    let [payload] = <[PathBuf; 1]>::try_from(payloads).unwrap_or_else(|_| {
        eprintln!("sg-update: expected one payload directory\n\n{HELP}");
        std::process::exit(1)
    });

    match update::run(&Options {
        payload,
        dry_run,
        reboot,
    }) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "sg-update: {} / {}: {}",
                error.phase, error.step, error.cause
            );
            if error.code == 1 {
                eprintln!("Refused. Nothing was written.");
            } else {
                eprintln!(
                    "The running slot was not written. Check fw_printenv sg_cur sg_next before rebooting."
                );
            }
            ExitCode::from(error.code)
        }
    }
}
