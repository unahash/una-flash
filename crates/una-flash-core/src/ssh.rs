use crate::{digest, hostname, validate_username, Request, Transport};
use anyhow::{anyhow, bail, ensure, Context, Result};
use ring::hmac;
use russh::client::{self, KeyboardInteractiveAuthResponse};
use russh::keys::ssh_key::known_hosts::{HostPatterns, KnownHosts, Marker};
use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
use russh::keys::ssh_key::{HashAlg, LineEnding};
use russh::keys::PublicKeyOrCertificate;
use russh::keys::{decode_secret_key, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{ChannelMsg, MethodKind};
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;
use zeroize::Zeroizing;

pub const DEFAULT_GENERATED_KEY_NAME: &str = "una-flash-ed25519";
pub const DEFAULT_GENERATED_KEY_COMMENT: &str = "una-flash";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedSshKey {
    pub private_key_path: PathBuf,
    pub public_key_path: PathBuf,
    pub public_key_openssh: String,
    pub fingerprint_sha256: String,
}

pub fn default_generated_key_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            return PathBuf::from(profile).join(".ssh");
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(local).join("una-flash").join("ssh");
        }
        crate::catalog::default_cache_dir().join("ssh")
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home).join(".ssh");
        }
        crate::catalog::default_cache_dir().join("ssh")
    }
}

fn validate_key_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty() && name.len() <= 64,
        "SSH key name must be 1-64 characters"
    );
    ensure!(
        name != "." && name != ".." && !name.contains(".."),
        "Invalid SSH key name: {name}"
    );
    ensure!(
        name.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
        "SSH key name may only contain letters, digits, '.', '_', or '-'"
    );
    Ok(())
}

fn ensure_key_dir(dir: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let existed = dir.exists();
    if !existed {
        builder
            .create(dir)
            .with_context(|| format!("Cannot create SSH key directory {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn public_key_path_for(private_key_path: &Path) -> PathBuf {
    let mut name = private_key_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".pub");
    private_key_path.with_file_name(name)
}

fn write_atomic_with_mode(
    dir: &Path,
    dest: &Path,
    bytes: &[u8],
    mode: u32,
    overwrite: bool,
) -> Result<()> {
    let mut temp = NamedTempFile::new_in(dir)
        .with_context(|| format!("Cannot create temp file in {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    temp.as_file_mut().write_all(bytes)?;
    temp.as_file_mut().flush()?;
    temp.as_file_mut().sync_all()?;
    if overwrite {
        temp.persist(dest)
            .map_err(|e| e.error)
            .with_context(|| format!("Cannot write {}", dest.display()))?;
    } else {
        temp.persist_noclobber(dest).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                anyhow!(
                    "KeyAlreadyExists: SSH key already exists at {}",
                    dest.display()
                )
            } else {
                anyhow!("Cannot write {}: {}", dest.display(), e.error)
            }
        })?;
    }
    Ok(())
}

pub fn inspect_ssh_public_key(
    private_key_path: &Path,
    passphrase: Option<&str>,
) -> Result<(String, String)> {
    let bytes = Zeroizing::new(read_small(private_key_path, MIB)?);
    let pem = std::str::from_utf8(&bytes).context("Expected an OpenSSH or PEM private key")?;
    let pass = passphrase.filter(|s| !s.is_empty());
    let public_key = if let Ok(key) = decode_secret_key(pem, pass) {
        key.public_key().clone()
    } else if pass.is_none() {
        let key = PrivateKey::from_openssh(pem)
            .context("Cannot read public key from the selected SSH identity")?;
        key.public_key().clone()
    } else {
        bail!("Cannot unlock the selected SSH identity");
    };
    let public_key_openssh = public_key
        .to_openssh()
        .context("Cannot encode SSH public key in OpenSSH format")?;
    let fingerprint_sha256 = public_key.fingerprint(HashAlg::Sha256).to_string();
    Ok((public_key_openssh, fingerprint_sha256))
}

pub fn load_existing_ed25519_keypair(private_key_path: &Path) -> Result<GeneratedSshKey> {
    let (public_key_openssh, fingerprint_sha256) = inspect_ssh_public_key(private_key_path, None)?;
    Ok(GeneratedSshKey {
        private_key_path: private_key_path.to_path_buf(),
        public_key_path: public_key_path_for(private_key_path),
        public_key_openssh,
        fingerprint_sha256,
    })
}

pub fn generate_ed25519_keypair(
    dir: &Path,
    name: &str,
    comment: &str,
    overwrite: bool,
) -> Result<GeneratedSshKey> {
    validate_key_name(name)?;
    ensure!(
        !comment.bytes().any(|b| b < 0x20 || b == 0x7f),
        "SSH key comment contains invalid control characters"
    );
    ensure_key_dir(dir)?;
    let private_key_path = dir.join(name);
    let public_key_path = dir.join(format!("{name}.pub"));
    if !overwrite && fs::symlink_metadata(&private_key_path).is_ok() {
        bail!(
            "KeyAlreadyExists: SSH key already exists at {}",
            private_key_path.display()
        );
    }

    let mut seed = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *seed)
        .map_err(|e| anyhow!("OS CSPRNG failed while generating Ed25519 SSH key: {e}"))?;
    let keypair = Ed25519Keypair::from_seed(&seed);
    let private_key = PrivateKey::new(KeypairData::Ed25519(keypair), comment.trim())
        .context("Failed constructing OpenSSH Ed25519 private key")?;
    let private_openssh = private_key
        .to_openssh(LineEnding::LF)
        .context("Failed encoding OpenSSH private key")?;
    let public_key = private_key.public_key();
    let public_key_openssh = public_key
        .to_openssh()
        .context("Failed encoding OpenSSH public key")?;
    let fingerprint_sha256 = public_key.fingerprint(HashAlg::Sha256).to_string();

    write_atomic_with_mode(
        dir,
        &private_key_path,
        private_openssh.as_bytes(),
        0o600,
        overwrite,
    )?;
    let pub_file_bytes = format!("{public_key_openssh}\n");
    if let Err(err) = write_atomic_with_mode(
        dir,
        &public_key_path,
        pub_file_bytes.as_bytes(),
        0o644,
        true,
    ) {
        if !overwrite {
            let _ = fs::remove_file(&private_key_path);
        }
        return Err(err);
    }

    Ok(GeneratedSshKey {
        private_key_path,
        public_key_path,
        public_key_openssh,
        fingerprint_sha256,
    })
}

const MIB: usize = 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(15);

const LEGACY_KEX_FALLBACKS: &[russh::kex::Name] = &[
    russh::kex::DH_G14_SHA1,
    russh::kex::DH_G1_SHA1,
    russh::kex::DH_GEX_SHA1,
];

const LEGACY_CIPHER_FALLBACKS: &[russh::cipher::Name] = &[
    russh::cipher::AES_256_CBC,
    russh::cipher::AES_128_CBC,
    russh::cipher::TRIPLE_DES_CBC,
];

const LEGACY_MAC_FALLBACKS: &[russh::mac::Name] =
    &[russh::mac::HMAC_SHA1_ETM, russh::mac::HMAC_SHA1];

const KEX_EXTENSIONS: &[russh::kex::Name] = &[
    russh::kex::EXTENSION_SUPPORT_AS_CLIENT,
    russh::kex::EXTENSION_SUPPORT_AS_SERVER,
    russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
];

fn extend_unique<T: Copy + PartialEq>(list: &mut Vec<T>, extra: &[T]) {
    for &item in extra {
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

fn ssh_client_config(host_trust: &HostTrust) -> Result<client::Config> {
    let mut config = client::Config {
        keepalive_interval: Some(Duration::from_secs(10)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    };

    // Preserve modern defaults first and append legacy Dropbear fallbacks before
    // KEX extension pseudo-algorithms (ext-info-* / kex-strict-*).
    let mut kex = Vec::with_capacity(config.preferred.kex.len() + LEGACY_KEX_FALLBACKS.len());
    let mut extensions = Vec::new();
    for &alg in config.preferred.kex.iter() {
        if KEX_EXTENSIONS.contains(&alg) {
            extensions.push(alg);
        } else {
            kex.push(alg);
        }
    }
    extend_unique(&mut kex, LEGACY_KEX_FALLBACKS);
    extend_unique(&mut kex, &extensions);
    config.preferred.kex = std::borrow::Cow::Owned(kex);

    let mut cipher = config.preferred.cipher.to_vec();
    extend_unique(&mut cipher, LEGACY_CIPHER_FALLBACKS);
    config.preferred.cipher = std::borrow::Cow::Owned(cipher);

    let mut mac = config.preferred.mac.to_vec();
    extend_unique(&mut mac, LEGACY_MAC_FALLBACKS);
    config.preferred.mac = std::borrow::Cow::Owned(mac);

    if let HostTrust::Pinned(pins) = host_trust {
        // A server can offer both Ed25519 and RSA while the operator pins only one.
        // Negotiate an available pinned algorithm, keeping russh's ordering and policy.
        config.preferred.key.to_mut().retain(|alg| {
            pins.allowed.iter().any(|key| {
                let pinned = key.algorithm();
                alg == &pinned
                    || matches!(
                        (alg, pinned),
                        (
                            russh::keys::Algorithm::Rsa { .. },
                            russh::keys::Algorithm::Rsa { .. }
                        )
                    )
            })
        });
        ensure!(
            !config.preferred.key.is_empty(),
            "No mutually supported pinned host-key algorithm"
        );
    }

    Ok(config)
}

fn read_small(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file =
        std::fs::File::open(path).with_context(|| format!("Cannot open {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() > 0 && metadata.len() <= limit as u64,
        "Unexpected SSH file size"
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "Excessive SSH file size");
    Ok(bytes)
}

// OpenSSH host patterns use '*' and '?'. Brackets in [host]:port are literal.
fn host_glob(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    while n < name.len() {
        if pattern.get(p) == Some(&b'*') {
            p += 1;
            star = Some((p, n));
        } else if pattern
            .get(p)
            .is_some_and(|c| *c == b'?' || c.eq_ignore_ascii_case(&name[n]))
        {
            p += 1;
            n += 1;
        } else if let Some((resume, last)) = star {
            n = last + 1;
            p = resume;
            star = Some((resume, n));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == b'*')
}

fn matches_host(pattern: &HostPatterns, target: &str) -> bool {
    match pattern {
        HostPatterns::HashedName { salt, hash } => hmac::verify(
            &hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, salt),
            target.as_bytes(),
            hash,
        )
        .is_ok(),
        HostPatterns::Patterns(list) => {
            let mut positive = false;
            for raw in list {
                if let Some(excluded) = raw.strip_prefix('!') {
                    if host_glob(excluded.as_bytes(), target.as_bytes()) {
                        return false;
                    }
                } else {
                    positive |= host_glob(raw.as_bytes(), target.as_bytes());
                }
            }
            positive
        }
    }
}

#[derive(Clone, Default)]
struct Pins {
    allowed: Vec<PublicKey>,
    revoked: Vec<PublicKey>,
}

impl Pins {
    fn parse(bytes: &[u8], host: &str, port: u16) -> Result<Self> {
        let target = if port == 22 {
            host.to_owned()
        } else {
            format!("[{host}]:{port}")
        };
        let mut pins = Self::default();
        for entry in KnownHosts::new(std::str::from_utf8(bytes)?) {
            let entry = entry.context("Invalid known_hosts file")?;
            if !matches_host(entry.host_patterns(), &target) {
                continue;
            }
            match entry.marker() {
                Some(Marker::Revoked) => pins.revoked.push(entry.public_key().clone()),
                None => pins.allowed.push(entry.public_key().clone()),
                _ => {}
            }
        }
        ensure!(
            !pins.allowed.is_empty(),
            "No pinned SSH host key for {target}"
        );
        Ok(pins)
    }

    fn accepts(&self, key: &PublicKey) -> bool {
        let same = |other: &PublicKey| other.key_data() == key.key_data();
        !self.revoked.iter().any(same) && self.allowed.iter().any(same)
    }
}

#[derive(Clone)]
enum HostTrust {
    Pinned(Pins),
    Tofu,
}

#[derive(Clone)]
struct HostVerifier {
    mode: HostTrust,
    seen_fingerprint: Arc<Mutex<Option<String>>>,
}

impl client::Handler for HostVerifier {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        presented: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = presented else {
            return Ok(false);
        };
        let fp = key.fingerprint(HashAlg::Sha256).to_string();
        let accepted = match &self.mode {
            HostTrust::Pinned(pins) => pins.accepts(key),
            HostTrust::Tofu => true,
        };
        if !accepted {
            return Ok(false);
        }
        let mut slot = self
            .seen_fingerprint
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref existing) = *slot {
            // Reject if the device presents a different key on rekey/reconnect within one session.
            return Ok(existing == &fp);
        }
        *slot = Some(fp);
        Ok(true)
    }
}

enum Identity {
    Key(Arc<PrivateKey>),
    Agent(PublicKey),
    Password(Zeroizing<String>),
}

impl Identity {
    fn load(req: &Request) -> Result<Self> {
        if let Some(key_path) = req
            .identity_file
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            let bytes = Zeroizing::new(read_small(key_path, MIB)?);
            let pem = std::str::from_utf8(&bytes).context("Expected an OpenSSH or PEM identity")?;
            if req.passphrase.as_deref().unwrap_or("").is_empty() {
                if let Ok(key) = PrivateKey::from_openssh(pem) {
                    if key.is_encrypted() {
                        return Ok(Self::Agent(key.public_key().clone()));
                    }
                }
            }
            let passphrase = req.passphrase.as_deref().filter(|s| !s.is_empty());
            return Ok(Self::Key(Arc::new(
                decode_secret_key(pem, passphrase)
                    .context("Cannot unlock the selected SSH identity")?,
            )));
        }
        if let Some(pass) = req.password.as_deref().filter(|p| !p.is_empty()) {
            return Ok(Self::Password(Zeroizing::new(pass.to_owned())));
        }
        bail!("Enter an SSH password or select an SSH private key")
    }
}

pub(crate) struct NativeSsh {
    rt: Runtime,
    host: String,
    port: u16,
    username: String,
    host_trust: HostTrust,
    tofu: bool,
    trust: String,
    seen_fingerprint: Arc<Mutex<Option<String>>>,
    host_key_fingerprint: Option<String>,
    identity: Identity,
    session: Option<client::Handle<HostVerifier>>,
}

impl NativeSsh {
    pub(crate) fn new(req: &Request) -> Result<Self> {
        let host = hostname(&req.host)?;
        let username = validate_username(&req.username)?;
        let (host_trust, tofu, trust) = match req
            .known_hosts
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            Some(path) => {
                let bytes = read_small(path, 4 * MIB)?;
                let pins = Pins::parse(&bytes, &host, req.port)?;
                (HostTrust::Pinned(pins), false, digest(&bytes))
            }
            None => (HostTrust::Tofu, true, String::new()),
        };
        let identity = Identity::load(req)?;
        let rt = Builder::new_current_thread().enable_all().build()?;
        Ok(Self {
            rt,
            host,
            port: req.port,
            username,
            host_trust,
            tofu,
            trust,
            seen_fingerprint: Arc::new(Mutex::new(None)),
            host_key_fingerprint: None,
            identity,
            session: None,
        })
    }

    async fn authenticate_password_or_kbd_interactive(
        session: &mut client::Handle<HostVerifier>,
        username: &str,
        password: &Zeroizing<String>,
    ) -> Result<()> {
        let auth = session
            .authenticate_password(username, password.as_str())
            .await?;
        if auth.success() {
            return Ok(());
        }
        let offer_kbd = match auth {
            russh::client::AuthResult::Failure {
                remaining_methods, ..
            } => remaining_methods.contains(&MethodKind::KeyboardInteractive),
            russh::client::AuthResult::Success => return Ok(()),
        };
        if offer_kbd {
            let mut resp = session
                .authenticate_keyboard_interactive_start(username, None)
                .await?;
            for _ in 0..4 {
                match resp {
                    KeyboardInteractiveAuthResponse::Success => return Ok(()),
                    KeyboardInteractiveAuthResponse::Failure { .. } => break,
                    KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let answers = prompts
                            .iter()
                            .map(|p| {
                                if p.echo && !p.prompt.to_ascii_lowercase().contains("password") {
                                    String::new()
                                } else {
                                    password.as_str().to_owned()
                                }
                            })
                            .collect();
                        resp = session
                            .authenticate_keyboard_interactive_respond(answers)
                            .await?;
                    }
                }
            }
        }
        bail!("Controller rejected the SSH username or password")
    }

    async fn connect(
        host: &str,
        port: u16,
        username: &str,
        host_trust: HostTrust,
        seen_fingerprint: Arc<Mutex<Option<String>>>,
        identity: &Identity,
    ) -> Result<client::Handle<HostVerifier>> {
        let config = ssh_client_config(&host_trust)?;
        let verifier = HostVerifier {
            mode: host_trust,
            seen_fingerprint,
        };
        let mut session = client::connect(Arc::new(config), (host, port), verifier)
            .await
            .context("SSH connection or host-key verification failed")?;
        match identity {
            Identity::Key(key) => {
                let algorithm = if matches!(
                    key.public_key().algorithm(),
                    russh::keys::Algorithm::Rsa { .. }
                ) {
                    session.best_supported_rsa_hash().await?.flatten()
                } else {
                    None
                };
                let auth = session
                    .authenticate_publickey(
                        username,
                        PrivateKeyWithHashAlg::new(key.clone(), algorithm),
                    )
                    .await?;
                ensure!(
                    auth.success(),
                    "The controller rejected the selected SSH identity"
                );
            }
            Identity::Agent(public) => {
                let algorithm = if matches!(public.algorithm(), russh::keys::Algorithm::Rsa { .. })
                {
                    session.best_supported_rsa_hash().await?.flatten()
                } else {
                    None
                };
                use russh::keys::agent::client::AgentClient;
                #[cfg(unix)]
                let agent = AgentClient::connect_env().await;
                #[cfg(windows)]
                let agent = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await;
                let mut agent = agent.context(
                    "Enter the private key passphrase or unlock this identity in ssh-agent",
                )?;
                let auth = session
                    .authenticate_publickey_with(username, public.clone(), algorithm, &mut agent)
                    .await?;
                ensure!(
                    auth.success(),
                    "The controller rejected the selected SSH identity"
                );
            }
            Identity::Password(password) => {
                Self::authenticate_password_or_kbd_interactive(&mut session, username, password)
                    .await?;
            }
        }
        Ok(session)
    }

    async fn command(
        session: &client::Handle<HostVerifier>,
        cmd: &str,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let channel = session.channel_open_session().await?;
        channel.exec(true, cmd).await?;
        let (mut rx, tx) = channel.split();
        let write = async {
            tx.data(data).await?;
            tx.eof().await?;
            Ok::<_, anyhow::Error>(())
        };
        let read = async {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let mut status = None;
            while let Some(message) = rx.wait().await {
                match message {
                    ChannelMsg::Data { data } => {
                        ensure!(stdout.len() + data.len() <= 4 * MIB, "Excessive SSH output");
                        stdout.extend_from_slice(&data);
                    }
                    ChannelMsg::ExtendedData { data, ext: 1 } => {
                        let amount = (8192 - stderr.len()).min(data.len());
                        stderr.extend_from_slice(&data[..amount]);
                    }
                    ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                    ChannelMsg::ExitSignal { .. } => {
                        bail!("Controller command terminated by signal")
                    }
                    ChannelMsg::Failure => bail!("Controller refused the SSH command"),
                    _ => {}
                }
            }
            let status = status.context("SSH channel closed before exit status")?;
            ensure!(
                status == 0,
                "Controller command failed ({status}): {}",
                String::from_utf8_lossy(&stderr).trim()
            );
            Ok(stdout)
        };
        let (_, stdout) = tokio::try_join!(write, read)?;
        Ok(stdout)
    }
    fn ensure_session(&mut self) -> Result<()> {
        if self.session.as_ref().is_none_or(|s| s.is_closed()) {
            let handle = self
                .rt
                .block_on(async {
                    timeout(
                        CONNECT,
                        Self::connect(
                            &self.host,
                            self.port,
                            &self.username,
                            self.host_trust.clone(),
                            Arc::clone(&self.seen_fingerprint),
                            &self.identity,
                        ),
                    )
                    .await
                })
                .context("SSH handshake timed out")??;
            if let Some(fp) = self
                .seen_fingerprint
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                if self.tofu {
                    self.trust = fp.clone();
                }
                self.host_key_fingerprint = Some(fp);
            }
            self.session = Some(handle);
        }
        Ok(())
    }
}

impl Transport for NativeSsh {
    fn trust(&self) -> &str {
        &self.trust
    }

    fn host_key_fingerprint(&self) -> Option<&str> {
        self.host_key_fingerprint.as_deref()
    }

    fn is_tofu(&self) -> bool {
        self.tofu
    }

    fn ensure_connected(&mut self) -> Result<()> {
        self.ensure_session()
    }

    fn run_raw(&mut self, cmd: &str, data: &[u8], limit: Duration) -> Result<Vec<u8>> {
        self.ensure_session()?;
        let result = self.rt.block_on(async {
            timeout(
                limit,
                Self::command(self.session.as_ref().unwrap(), cmd, data),
            )
            .await
        });
        match result {
            Ok(Ok(bytes)) => Ok(bytes),
            error => {
                // A failed command may already have run on the controller. Never replay it here.
                self.session.take();
                match error {
                    Ok(Err(err)) => Err(err),
                    _ => Err(anyhow!("Controller command timed out")),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const KEY2: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

    #[test]
    fn ssh_client_config_supports_legacy_dropbear_algorithms_after_modern_defaults() {
        let config = ssh_client_config(&HostTrust::Tofu).unwrap();

        let kex = &*config.preferred.kex;
        assert_eq!(kex[0], russh::kex::MLKEM768X25519_SHA256);
        assert_eq!(kex[1], russh::kex::CURVE25519);
        let ext_pos = kex
            .iter()
            .position(|a| *a == russh::kex::EXTENSION_SUPPORT_AS_CLIENT)
            .expect("missing ext-info-c");
        for legacy in [
            russh::kex::DH_G14_SHA1,
            russh::kex::DH_G1_SHA1,
            russh::kex::DH_GEX_SHA1,
        ] {
            let pos = kex
                .iter()
                .position(|a| *a == legacy)
                .unwrap_or_else(|| panic!("missing legacy kex {legacy:?}"));
            assert!(
                pos > 1 && pos < ext_pos,
                "legacy kex {legacy:?} at {pos} should follow modern defaults and precede ext-info-c at {ext_pos}"
            );
            assert_eq!(
                kex.iter().filter(|a| **a == legacy).count(),
                1,
                "duplicate kex {legacy:?}"
            );
        }
        assert!(kex.contains(&russh::kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT));

        let mac = &*config.preferred.mac;
        assert_eq!(mac[0], russh::mac::HMAC_SHA512_ETM);
        for legacy in [russh::mac::HMAC_SHA1_ETM, russh::mac::HMAC_SHA1] {
            assert!(mac.contains(&legacy), "missing legacy mac {legacy:?}");
            assert_eq!(
                mac.iter().filter(|a| **a == legacy).count(),
                1,
                "duplicate mac {legacy:?}"
            );
        }

        let cipher = &*config.preferred.cipher;
        assert_eq!(cipher[0], russh::cipher::CHACHA20_POLY1305);
        for legacy in [
            russh::cipher::AES_256_CBC,
            russh::cipher::AES_128_CBC,
            russh::cipher::TRIPLE_DES_CBC,
        ] {
            assert!(cipher.contains(&legacy), "missing legacy cipher {legacy:?}");
            assert_eq!(
                cipher.iter().filter(|a| **a == legacy).count(),
                1,
                "duplicate cipher {legacy:?}"
            );
        }

        assert!(config
            .preferred
            .key
            .contains(&russh::keys::Algorithm::Rsa { hash: None }));
    }

    #[test]
    fn ssh_client_config_pinned_filters_host_keys_without_stripping_legacy_fallbacks() {
        let ed25519 = PublicKey::from_openssh(KEY).unwrap();
        let pins = Pins {
            allowed: vec![ed25519],
            revoked: Vec::new(),
        };
        let config = ssh_client_config(&HostTrust::Pinned(pins)).unwrap();

        assert_eq!(&*config.preferred.key, &[russh::keys::Algorithm::Ed25519]);
        assert!(config.preferred.kex.contains(&russh::kex::DH_G14_SHA1));
        assert!(config.preferred.kex.contains(&russh::kex::DH_G1_SHA1));
        assert!(config.preferred.kex.contains(&russh::kex::DH_GEX_SHA1));
        assert!(config.preferred.mac.contains(&russh::mac::HMAC_SHA1));
        assert!(config.preferred.mac.contains(&russh::mac::HMAC_SHA1_ETM));
        assert!(config
            .preferred
            .cipher
            .contains(&russh::cipher::AES_256_CBC));
        assert!(config
            .preferred
            .cipher
            .contains(&russh::cipher::AES_128_CBC));
        assert!(config
            .preferred
            .cipher
            .contains(&russh::cipher::TRIPLE_DES_CBC));
    }

    #[test]
    fn exact_port_negation_and_revocation() {
        let key = PublicKey::from_openssh(KEY).unwrap();
        let data = format!("[first]:2244,[second]:2244 {KEY} first pin\n!blocked,*.local {KEY}\n@revoked [second]:2244 {KEY}\n");
        assert!(Pins::parse(data.as_bytes(), "first", 2244)
            .unwrap()
            .accepts(&key));
        assert!(Pins::parse(data.as_bytes(), "first", 22).is_err());
        assert!(!Pins::parse(data.as_bytes(), "second", 2244)
            .unwrap()
            .accepts(&key));
        assert!(Pins::parse(data.as_bytes(), "miner.local", 22)
            .unwrap()
            .accepts(&key));
        let rule = format!("!ignored.local,*.local {KEY}");
        assert!(Pins::parse(rule.as_bytes(), "ignored.local", 22).is_err());
    }

    #[test]
    fn password_tofu_and_auth_validation() {
        let base = Request {
            action: crate::Action::Check,
            host: "192.168.1.50".into(),
            port: 22,
            username: "root".into(),
            password: Some("root".into()),
            identity_file: None,
            known_hosts: None,
            firmware: PathBuf::new(),
            sha256: String::new(),
            confirm: None,
            backup_dir: PathBuf::new(),
            passphrase: None,
            allow_unsigned_local: false,
        };
        let ssh = NativeSsh::new(&base).unwrap();
        assert!(ssh.is_tofu());
        assert_eq!(ssh.username, "root");

        // Debug must redact secrets.
        let dbg = format!("{base:?}");
        assert!(!dbg.contains("root\")"));
        assert!(dbg.contains("<redacted>"));

        // Missing both key and password must return a clear error.
        let mut missing_auth = base.clone();
        missing_auth.password = None;
        let err = NativeSsh::new(&missing_auth).err().unwrap().to_string();
        assert!(err.contains("SSH password"));

        let mut empty_pass = base.clone();
        empty_pass.password = Some(String::new());
        assert!(NativeSsh::new(&empty_pass).is_err());

        // Unsafe usernames must be rejected.
        for bad in ["", " ", "-root", "root;id", "a b", "root\n"] {
            let mut req = base.clone();
            req.username = bad.into();
            assert!(NativeSsh::new(&req).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn tofu_records_fingerprint_and_rejects_key_change() {
        use russh::client::Handler;
        let key1 = PublicKey::from_openssh(KEY).unwrap();
        let key2 = PublicKey::from_openssh(KEY2).unwrap();
        let seen = Arc::new(Mutex::new(None));
        let mut verifier = HostVerifier {
            mode: HostTrust::Tofu,
            seen_fingerprint: Arc::clone(&seen),
        };
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let first = rt
            .block_on(verifier.check_server_key(&key1.clone().into()))
            .unwrap();
        assert!(first);
        let fp = seen.lock().unwrap().clone().unwrap();
        assert!(fp.starts_with("SHA256:"), "unexpected fingerprint: {fp}");

        let same_again = rt
            .block_on(verifier.check_server_key(&key1.into()))
            .unwrap();
        assert!(same_again);

        let changed = rt
            .block_on(verifier.check_server_key(&key2.into()))
            .unwrap();
        assert!(!changed);
    }

    #[test]
    fn generate_ed25519_keypair_creates_valid_openssh_keys_and_enforces_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let key_dir = tmp.path().join("ssh");
        let generated = generate_ed25519_keypair(
            &key_dir,
            DEFAULT_GENERATED_KEY_NAME,
            DEFAULT_GENERATED_KEY_COMMENT,
            false,
        )
        .unwrap();

        assert_eq!(
            generated.private_key_path,
            key_dir.join(DEFAULT_GENERATED_KEY_NAME)
        );
        assert_eq!(
            generated.public_key_path,
            key_dir.join(format!("{DEFAULT_GENERATED_KEY_NAME}.pub"))
        );
        assert!(generated.fingerprint_sha256.starts_with("SHA256:"));
        assert!(generated.public_key_openssh.starts_with("ssh-ed25519 "));
        assert!(generated.public_key_openssh.ends_with(" una-flash"));

        let priv_text = fs::read_to_string(&generated.private_key_path).unwrap();
        assert!(priv_text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
        assert!(!priv_text.contains("\r\n"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::metadata(&key_dir).unwrap().permissions().mode() & 0o777;
            let priv_mode = fs::metadata(&generated.private_key_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let pub_mode = fs::metadata(&generated.public_key_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(priv_mode, 0o600);
            assert_eq!(pub_mode, 0o644);
        }

        let decoded = decode_secret_key(&priv_text, None).unwrap();
        let pub_file = fs::read_to_string(&generated.public_key_path).unwrap();
        assert_eq!(pub_file, format!("{}\n", generated.public_key_openssh));
        let parsed_pub = PublicKey::from_openssh(pub_file.trim()).unwrap();
        assert_eq!(parsed_pub.key_data(), decoded.public_key().key_data());
        assert_eq!(
            parsed_pub.comment().as_str().unwrap(),
            DEFAULT_GENERATED_KEY_COMMENT
        );
        assert_eq!(
            parsed_pub.fingerprint(HashAlg::Sha256).to_string(),
            generated.fingerprint_sha256
        );

        let (inspected_pub, inspected_fp) =
            inspect_ssh_public_key(&generated.private_key_path, None).unwrap();
        assert_eq!(inspected_pub, generated.public_key_openssh);
        assert_eq!(inspected_fp, generated.fingerprint_sha256);

        let loaded = load_existing_ed25519_keypair(&generated.private_key_path).unwrap();
        assert_eq!(loaded, generated);

        // Overwrite=false must refuse and leave original key bytes untouched.
        let err = generate_ed25519_keypair(
            &key_dir,
            DEFAULT_GENERATED_KEY_NAME,
            DEFAULT_GENERATED_KEY_COMMENT,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("KeyAlreadyExists"));
        assert_eq!(
            fs::read_to_string(&generated.private_key_path).unwrap(),
            priv_text
        );

        // Overwrite=true must succeed and produce a distinct key.
        let regenerated = generate_ed25519_keypair(
            &key_dir,
            DEFAULT_GENERATED_KEY_NAME,
            "una-flash-rotated",
            true,
        )
        .unwrap();
        assert_ne!(regenerated.fingerprint_sha256, generated.fingerprint_sha256);
        assert_ne!(regenerated.public_key_openssh, generated.public_key_openssh);
        assert!(regenerated
            .public_key_openssh
            .ends_with(" una-flash-rotated"));
    }

    #[test]
    fn generate_ed25519_keypair_rejects_unsafe_names() {
        let tmp = tempfile::tempdir().unwrap();
        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "a/../b",
            "dir/key",
            "dir\\key",
            "bad name",
            "key\nname",
        ] {
            assert!(
                generate_ed25519_keypair(tmp.path(), bad, "una-flash", false).is_err(),
                "expected error for key name {bad:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires local OpenSSH sshd and permission to bind a loopback port"]
    fn loopback_openssh() -> Result<()> {
        use std::{
            net::TcpListener,
            process::{Child, Command, Stdio},
            thread,
        };
        struct Server(Child);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fn key(path: &Path, phrase: &str) -> Result<()> {
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", phrase, "-f"])
                .arg(path)
                .status()?;
            ensure!(status.success(), "ssh-keygen failed");
            Ok(())
        }
        let host = root.join("host");
        let user = root.join("identity");
        key(&host, "")?;
        key(&user, "test phrase")?;
        let bind = TcpListener::bind("127.0.0.1:0")?;
        let port = bind.local_addr()?.port();
        let target = format!("[127.0.0.1]:{port}");
        let trust = root.join("known_hosts");
        fs::write(
            &trust,
            format!(
                "{target} {}",
                fs::read_to_string(host.with_extension("pub"))?
            ),
        )?;
        ensure!(
            Command::new("ssh-keygen")
                .args(["-q", "-H", "-f"])
                .arg(&trust)
                .output()?
                .status
                .success(),
            "Hashing hostnames failed"
        );
        // Force one inert helper for all commands and disable forwarding and passwords.
        let responder = root.join("reply");
        fs::write(&responder, b"#!/bin/sh\ncase \"$SSH_ORIGINAL_COMMAND\" in\n echo) cat;;\n error) echo test-error >&2; exit 9;;\n *) exit 1;;\nesac\n")?;
        let conf = root.join("sshd_config");
        fs::write(&conf,format!("Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\nForceCommand /bin/sh {}\nAllowUsers root\nPermitRootLogin prohibit-password\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nAuthenticationMethods publickey\nUsePAM no\nStrictModes no\nDisableForwarding yes\nPermitTTY no\n",
            host.display(),root.join("pid").display(),user.with_extension("pub").display(),responder.display()))?;
        drop(bind);
        let mut server = Server(
            Command::new("/usr/sbin/sshd")
                .args(["-D", "-e", "-f"])
                .arg(&conf)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()?,
        );
        for _ in 0..50 {
            ensure!(
                server.0.try_wait()?.is_none(),
                "Local test sshd did not start"
            );
            if root.join("pid").exists() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let req = Request {
            action: crate::Action::Check,
            host: "127.0.0.1".into(),
            port,
            username: "root".into(),
            password: None,
            identity_file: Some(user.clone()),
            known_hosts: Some(trust.clone()),
            firmware: PathBuf::new(),
            sha256: String::new(),
            confirm: None,
            backup_dir: PathBuf::new(),
            passphrase: Some("test phrase".into()),
            allow_unsigned_local: false,
        };
        let mut ssh = NativeSsh::new(&req)?;
        let payload: Vec<u8> = (0..1_200_000).map(|i| (i % 251) as u8).collect();
        assert_eq!(
            ssh.run_raw("echo", &payload, Duration::from_secs(8))?,
            payload
        );
        assert!(ssh
            .run_raw("error", &[], Duration::from_secs(5))
            .unwrap_err()
            .to_string()
            .contains("test-error"));
        fs::write(
            trust,
            format!(
                "{target} {}",
                fs::read_to_string(user.with_extension("pub"))?
            ),
        )?;
        let mut other = NativeSsh::new(&req)?;
        assert!(other
            .run_raw("echo", b"denied", Duration::from_secs(5))
            .is_err());
        Ok(())
    }
}
