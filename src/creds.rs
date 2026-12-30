use std::ffi::OsStr;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::Context;

use crate::paths::Paths;

/// Return `GOGGINS_TOKEN` when set, otherwise decrypt the `api-token` credential.
pub fn api_token(p: &Paths) -> anyhow::Result<String> {
    if let Some(t) = std::env::var("GOGGINS_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
    {
        return Ok(t);
    }
    get(p, "api-token")
}

/// Decrypt the user-scoped systemd credential `name`.
pub fn get(p: &Paths, name: &str) -> anyhow::Result<String> {
    let path = cred_path(p, name)?;
    let out = systemd_creds("decrypt", name, &[path.as_os_str(), OsStr::new("-")], b"")?;
    String::from_utf8(out).with_context(|| format!("credential {name} is not UTF-8"))
}

/// Encrypt `value` as the user-scoped systemd credential `name`.
pub fn set(p: &Paths, name: &str, value: &str) -> anyhow::Result<()> {
    let path = cred_path(p, name)?;
    std::fs::create_dir_all(&p.creds).with_context(|| format!("creating {}", p.creds.display()))?;
    systemd_creds(
        "encrypt",
        name,
        &[OsStr::new("-"), path.as_os_str()],
        value.as_bytes(),
    )?;
    Ok(())
}

fn cred_path(p: &Paths, name: &str) -> anyhow::Result<PathBuf> {
    let valid = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    anyhow::ensure!(valid, "invalid credential name {name:?}: use [a-z0-9-]");
    Ok(p.creds.join(format!("{name}.cred")))
}

/// Run `systemd-creds <verb> --user --name=<name> <files>` with `input` on stdin; returns stdout.
fn systemd_creds(
    verb: &str,
    name: &str,
    files: &[&OsStr],
    input: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let mut child = Command::new("systemd-creds")
        .args([verb, "--user", &format!("--name={name}")])
        .args(files)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawning systemd-creds")?;
    child
        .stdin
        .take()
        .context("systemd-creds stdin")?
        .write_all(input)?;
    let out = child
        .wait_with_output()
        .context("waiting for systemd-creds")?;
    anyhow::ensure!(
        out.status.success(),
        "systemd-creds {verb} --user --name={name} failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}
