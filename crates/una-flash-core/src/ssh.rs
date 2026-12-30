use crate::{digest, hostname, validate_username, Request, Transport};
use anyhow::{anyhow, bail, ensure, Context, Result};
use ring::hmac;
use russh::client::{self, KeyboardInteractiveAuthResponse};
use russh::keys::ssh_key::known_hosts::{HostPatterns, KnownHosts, Marker};
use russh::keys::ssh_key::HashAlg;
use russh::keys::PublicKeyOrCertificate;
use russh::keys::{decode_secret_key, PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{ChannelMsg, MethodKind};
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};
use tokio::time::timeout;
use zeroize::Zeroizing;

const MIB: usize = 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(15);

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
        let mut config = client::Config {
            keepalive_interval: Some(Duration::from_secs(10)),
            keepalive_max: 3,
            nodelay: true,
            ..Default::default()
        };
        if let HostTrust::Pinned(ref pins) = host_trust {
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

    fn run_raw(&mut self, cmd: &str, data: &[u8], limit: Duration) -> Result<Vec<u8>> {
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
