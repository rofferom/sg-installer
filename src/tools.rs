use crate::Result;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Resolve a tool by absolute path. `SG_TOOL_PATH`, a
/// colon-separated directory list searched first, exists for host tests.
pub fn find(tool: &str) -> Result<PathBuf> {
    let extra = std::env::var_os("SG_TOOL_PATH").unwrap_or_default();
    std::env::split_paths(&extra)
        .filter(|dir| dir.is_absolute())
        .chain(
            ["/usr/sbin", "/usr/bin", "/sbin", "/bin"]
                .iter()
                .map(PathBuf::from),
        )
        .map(|dir| dir.join(tool))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("{tool} is required").into())
}

pub fn run(tool: &str, args: &[&str], input: Option<&[u8]>) -> Result<Output> {
    let path = find(tool)?;
    eprintln!("sg-installer: {} {args:?}", path.display());
    let mut child = Command::new(&path)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let sent = input.map(|bytes| child.stdin.take().unwrap().write_all(bytes));
    let output = child.wait_with_output()?;
    if let Some(sent) = sent
        && output.status.success()
    {
        sent?;
    }
    Ok(output)
}

pub fn checked(tool: &str, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let output = run(tool, args, input)?;
    check_status(tool, &output)?;
    Ok(output.stdout)
}

pub fn check_status(tool: &str, output: &Output) -> Result<()> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!("{tool} exited with {}: {}", output.status, stderr.trim()).into());
    }
    if !stderr.trim().is_empty() {
        eprintln!("sg-installer: {tool}: {}", stderr.trim());
    }
    Ok(())
}

pub fn text_path(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| format!("path is not UTF-8: {}", path.display()).into())
}

pub fn fd_path(file: &std::fs::File) -> PathBuf {
    use std::os::fd::AsRawFd;
    PathBuf::from(format!(
        "/proc/{}/fd/{}",
        std::process::id(),
        file.as_raw_fd()
    ))
}
