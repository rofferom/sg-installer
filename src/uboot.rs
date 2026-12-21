use crate::{Result, tools};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

pub const OFFSET: u64 = 0x3f8000;
pub const SIZE: usize = 0x8000;

type Variables<'a> = BTreeMap<&'a [u8], &'a [u8]>;

#[derive(PartialEq, Eq)]
enum Entries {
    Strict,
    Legacy,
}

fn records(bytes: &[u8]) -> Result<&[u8]> {
    if bytes.len() != SIZE {
        return Err(format!("U-Boot environment must be {SIZE} bytes").into());
    }
    let (crc, data) = bytes.split_at(4);
    if crc != crc32fast::hash(data).to_le_bytes() {
        return Err("U-Boot environment CRC mismatch".into());
    }
    let end = data
        .windows(2)
        .position(|pair| pair == b"\0\0")
        .ok_or("U-Boot environment has no double-NUL terminator")?;
    Ok(&data[..end])
}

fn variables(bytes: &[u8], entries: Entries) -> Result<Variables<'_>> {
    let data = records(bytes)?;
    let mut vars = BTreeMap::new();
    if data.is_empty() {
        return Ok(vars);
    }
    for entry in data.split(|byte| *byte == 0) {
        let Some(split) = entry
            .iter()
            .position(|byte| *byte == b'=')
            .filter(|i| *i != 0)
        else {
            if entries == Entries::Legacy {
                continue;
            }
            return Err("invalid U-Boot environment entry".into());
        };
        if vars.insert(&entry[..split], &entry[split + 1..]).is_some() && entries == Entries::Strict
        {
            return Err("duplicate U-Boot environment variable".into());
        }
    }
    Ok(vars)
}

/// The variables of a stored environment region, after its CRC check, with
/// U-Boot's import semantics: the last record of a name wins and records
/// without a name are skipped.
pub fn parse(bytes: &[u8]) -> Result<BTreeMap<String, String>> {
    Ok(variables(bytes, Entries::Legacy)?
        .into_iter()
        .map(|(name, value)| {
            (
                String::from_utf8_lossy(name).into_owned(),
                String::from_utf8_lossy(value).into_owned(),
            )
        })
        .collect())
}

pub fn check_final(bytes: &[u8]) -> Result<()> {
    let vars = variables(bytes, Entries::Strict)?;
    let required = [
        ("bootcmd", "run sg_bootcmd"),
        ("sg_cur", "a"),
        ("sg_next", "a"),
        ("sg_try", "0"),
    ];
    for (name, value) in required {
        if vars.get(name.as_bytes()).copied() != Some(value.as_bytes()) {
            return Err(format!("shadow-ab requires {name}={value}").into());
        }
    }
    if vars
        .get(b"sg_bootcmd".as_slice())
        .is_none_or(|value| value.is_empty())
    {
        return Err("shadow-ab is missing the sg_bootcmd script".into());
    }
    if !matches!(
        vars.get(b"sg_limit".as_slice()).copied(),
        Some([b'1'..=b'9'])
    ) {
        return Err("shadow-ab requires a single-digit sg_limit from 1 to 9".into());
    }
    if vars.keys().any(|name| {
        name.starts_with(b"usbupd_")
            || matches!(*name, b"sg_failed" | b"cpuid#" | b"serial#" | b"ethaddr")
            || (name.starts_with(b"eth") && name.ends_with(b"addr"))
    }) {
        return Err("shadow-ab contains an arming, failed-slot or identity variable".into());
    }
    Ok(())
}

pub fn check_single_extlinux(bytes: &[u8]) -> Result<()> {
    let vars = variables(bytes, Entries::Strict)?;
    let required = include_str!("single-extlinux.env").lines();
    if vars.len() != required.clone().count() {
        return Err("single-extlinux contains the wrong set of variables".into());
    }
    for line in required {
        let (name, value) = line.split_once('=').expect("single-extlinux name=value");
        if vars.get(name.as_bytes()).copied() != Some(value.as_bytes()) {
            return Err(format!("single-extlinux requires {name}={value}").into());
        }
    }
    Ok(())
}

pub fn compare_variables(expected: &[u8], actual: &[u8]) -> Result<()> {
    let want = variables(expected, Entries::Strict)?;
    let got = variables(actual, Entries::Strict)?;
    for variable in want.keys().chain(got.keys()) {
        if want.get(variable) != got.get(variable) {
            return Err(format!(
                "environment read-back differs at {}",
                String::from_utf8_lossy(variable)
            )
            .into());
        }
    }
    Ok(())
}

pub fn prepare_counter(bytes: &[u8], emmc: bool) -> Result<Vec<u8>> {
    if emmc {
        // Use the same importer and writer that deploy will use on the device.
        // The snapshot and its config stay in the initramfs's writable memory.
        records(bytes)?;
        let dir = std::env::temp_dir().join(format!("sg-installer-env-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let result = prepare_snapshot(bytes, &dir);
        let cleanup = fs::remove_dir_all(dir);
        let reset = result?;
        cleanup?;
        return Ok(reset);
    }

    // The host simulator supports the legacy records without requiring the
    // target's U-Boot tools.
    let mut vars = variables(bytes, Entries::Legacy)?;
    vars.insert(b"usbupd_try", b"0");
    let mut data = Vec::with_capacity(SIZE - 4);
    for (name, value) in vars {
        data.extend_from_slice(name);
        data.push(b'=');
        data.extend_from_slice(value);
        data.push(0);
    }
    data.push(0);
    if data.len() > SIZE - 4 {
        return Err("U-Boot environment has no room for usbupd_try".into());
    }
    data.resize(SIZE - 4, 0xff);
    let mut bytes = crc32fast::hash(&data).to_le_bytes().to_vec();
    bytes.extend(data);
    Ok(bytes)
}

fn prepare_snapshot(bytes: &[u8], dir: &Path) -> Result<Vec<u8>> {
    let snapshot = dir.join("environment.bin");
    let config = dir.join("fw-env.config");
    fs::write(&snapshot, bytes)?;
    fs::write(
        &config,
        format!("{} 0x0 0x{SIZE:x}\n", tools::text_path(&snapshot)?),
    )?;
    let output = tools::run(
        "fw_setenv",
        &["-c", tools::text_path(&config)?, "usbupd_try", "0"],
        None,
    )?;
    tools::check_status("fw_setenv", &output)?;
    if !output.stderr.is_empty() {
        return Err("fw_setenv could not update the current environment snapshot cleanly".into());
    }
    let reset = fs::read(&snapshot)?;
    // fw_setenv leaves the original bytes in place if the counter is already 0.
    let vars = variables(&reset, Entries::Legacy)?;
    if vars.get(b"usbupd_try".as_slice()).copied() != Some(b"0") {
        return Err("fw_setenv did not reset usbupd_try in the environment snapshot".into());
    }
    Ok(reset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_environment_imports_legacy_records() {
        let entries =
            b"mode=first\0usbupd_try=2\0bare-record\0=empty-name\0mode=last\0usbupd_try=3\0\0";
        let mut data = entries.to_vec();
        data.resize(SIZE - 4, 0xff);
        let mut original = crc32fast::hash(&data).to_le_bytes().to_vec();
        original.extend(data);

        let reset = prepare_counter(&original, false).unwrap();
        let vars = variables(&reset, Entries::Strict).unwrap();
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[b"mode".as_slice()], b"last");
        assert_eq!(vars[b"usbupd_try".as_slice()], b"0");
        assert!(
            check_final(&original)
                .unwrap_err()
                .to_string()
                .contains("invalid U-Boot environment entry")
        );
        assert!(compare_variables(&reset, &original).is_err());
    }
}
