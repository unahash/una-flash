//! Shared authenticated firmware installation workflow for UNA Flash.
pub mod backup;
pub mod catalog;
pub mod esp32;
pub mod release;
pub mod signing;
pub mod ssh;
mod transaction;

use anyhow::{bail, ensure, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Check,
    Install,
    Status,
}

#[derive(Clone)]
pub struct Request {
    pub action: Action,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub identity_file: Option<PathBuf>,
    pub known_hosts: Option<PathBuf>,
    pub firmware: PathBuf,
    pub sha256: String,
    pub confirm: Option<String>,
    pub backup_dir: PathBuf,
    pub passphrase: Option<String>,
    pub allow_unsigned_local: bool,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("action", &self.action)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("identity_file", &self.identity_file)
            .field("known_hosts", &self.known_hosts)
            .field("firmware", &self.firmware)
            .field("sha256", &self.sha256)
            .field("confirm", &self.confirm.as_ref().map(|_| "<set>"))
            .field("backup_dir", &self.backup_dir)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .field("allow_unsigned_local", &self.allow_unsigned_local)
            .finish()
    }
}

pub(crate) trait Transport {
    fn ensure_connected(&mut self) -> Result<()> {
        Ok(())
    }
    fn run_raw(&mut self, command: &str, data: &[u8], timeout: Duration) -> Result<Vec<u8>>;
    fn trust(&self) -> &str;
    fn host_key_fingerprint(&self) -> Option<&str> {
        None
    }
    fn is_tofu(&self) -> bool {
        false
    }
}

pub fn validate_username(value: &str) -> Result<String> {
    ensure!(
        !value.bytes().any(|b| b < 0x20 || b == 0x7f),
        "SSH username contains invalid control characters"
    );
    let trimmed = value.trim();
    ensure!(
        !trimmed.is_empty() && trimmed.len() <= 64,
        "Enter a valid SSH username (1-64 characters)"
    );
    ensure!(
        !trimmed.starts_with('-')
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
        "SSH username contains invalid characters"
    );
    Ok(trimmed.to_owned())
}

pub fn hostname(value: &str) -> Result<String> {
    if let Ok(ip) = value.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    let labels = value.strip_suffix('.').unwrap_or(value);
    if value.len() > 253
        || !labels.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes[0].is_ascii_alphanumeric()
                && bytes[bytes.len() - 1].is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        })
    {
        bail!("Expected an IP address or a DNS hostname");
    }
    Ok(value.to_ascii_lowercase())
}

pub(crate) fn digest(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub use release::{
    prepare_sd_dir, prepare_sd_dir_with_options, verify_public_release,
    verify_public_release_with_options, ReleaseVerifyOptions, SdPrepareOptions,
};

/// Validate the complete local release before opening the first SSH connection.
pub fn execute(req: &Request, progress: impl FnMut(&str)) -> Result<Value> {
    let host = hostname(&req.host)?;
    ensure!(req.port != 0, "Invalid SSH port");
    let release = release::Release::open_with_options(
        &req.firmware,
        &req.sha256,
        ReleaseVerifyOptions {
            allow_unsigned_local: req.allow_unsigned_local,
        },
    )?;
    let mut ssh = ssh::NativeSsh::new(req)?;
    transaction::operate(req, &host, &mut ssh, &release, progress)
}

/// Send a safe reboot command over SSH using the same host, auth, and host-key verification
/// rules as `execute`. Treats immediate SSH channel EOF/disconnect after sending the command
/// as success while surfacing genuine connection, authentication, and host-key errors.
pub fn reboot_controller(req: &Request) -> Result<Value> {
    let _host = hostname(&req.host)?;
    ensure!(req.port != 0, "Invalid SSH port");
    let mut ssh = ssh::NativeSsh::new(req)?;
    transaction::reboot_with_transport(&mut ssh)
}
