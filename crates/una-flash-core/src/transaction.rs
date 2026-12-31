use crate::backup;
use crate::release::{Release, KERNEL};
use crate::{digest, Action, Request, Transport};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const PROBE: &str = "set -eu\ncat /sys/class/net/eth0/address /proc/sys/kernel/random/boot_id\nif test -f /etc/una/boot-mode; then cat /etc/una/boot-mode; else echo stock; fi";
const DEVICE_SCRIPT: &str = include_str!("../../../device.sh");
#[cfg(has_embedded_mtd_helper)]
pub(crate) const EMBEDDED_MTD_HELPER: Option<&'static [u8]> = Some(include_bytes!(concat!(
    env!("OUT_DIR"),
    "/una-mtd-helper.bin"
)));
#[cfg(not(has_embedded_mtd_helper))]
pub(crate) const EMBEDDED_MTD_HELPER: Option<&'static [u8]> = None;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Stock,
    Runtime,
    Recovery,
}

impl Mode {
    fn from_probe(name: &str) -> Result<Self> {
        match name {
            "installer" => Ok(Self::Recovery),
            "stock" => Ok(Self::Stock),
            "runtime" => Ok(Self::Runtime),
            _ => bail!("Unsupported controller boot mode"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::Runtime => "runtime",
            Self::Recovery => "recovery",
        }
    }

    fn root(self) -> &'static str {
        if self == Self::Stock {
            "/dev"
        } else {
            "/run"
        }
    }

    fn nohup(self) -> &'static str {
        match self {
            Self::Stock | Self::Runtime => "/usr/bin/nohup",
            Self::Recovery => "/bin/nohup",
        }
    }
}

pub(crate) fn is_valid_mac(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 17
        && bytes.iter().enumerate().all(|(i, &b)| {
            if i % 3 == 2 {
                b == b':'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}

fn output(ssh: &mut impl Transport, command: &str, data: &[u8], seconds: u64) -> Result<String> {
    let bytes = ssh.run_raw(command, data, Duration::from_secs(seconds))?;
    Ok(String::from_utf8(bytes)
        .context("Controller returned invalid text")?
        .trim()
        .to_owned())
}

fn valid_boot_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}

/// Bind confirmation tokens deterministically to the endpoint, boot ID, release, and SSH trust.
fn confirmation(result: &Value, trust: &str) -> Result<String> {
    let obj = result
        .as_object()
        .context("Confirmation payload must be a JSON object")?;
    let mut fields: Vec<_> = obj.iter().collect();
    fields.sort_unstable_by_key(|(k, _)| k.as_str());
    let json_fields = fields
        .into_iter()
        .map(|(k, v)| format!("{}: {}", json!(k), v))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(digest(
        format!("[{{{json_fields}}}, {}]", json!(trust)).as_bytes(),
    ))
}

fn cleanup_command(work: &str) -> String {
    format!("rm -f {work}/job.sh {work}/candidate.img {work}/backup.img {work}/una-mtd-helper; rmdir {work}")
}

fn wait_for_result(
    ssh: &mut impl Transport,
    state: &str,
    release: &str,
    progress: &mut impl FnMut(&str),
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(900);
    let status_cmd = format!("test \"$(cat {state}/release)\" = {release} && cat {state}/status");
    let mut previous = String::new();
    while Instant::now() < deadline {
        let status =
            output(ssh, &status_cmd, &[], 35).unwrap_or_else(|_| "waiting_for_status".to_owned());
        if status != previous {
            progress(&status);
            previous.clone_from(&status);
        }
        match status.as_str() {
            "verified" => return Ok(()),
            "preflight_failed" | "restored" | "restore_failed" | "install_failed"
            | "cleanup_failed" => bail!("Installation stopped: {status}. Device log: {state}/log"),
            _ => std::thread::sleep(Duration::from_secs(2)),
        }
    }
    bail!("No final result received. Leave power on and use UNA Flash Status. Device log: {state}/log")
}

pub(crate) fn operate(
    req: &Request,
    host: &str,
    ssh: &mut impl Transport,
    release: &Release,
    mut progress: impl FnMut(&str),
) -> Result<Value> {
    let probe = output(ssh, PROBE, &[], 120)?;
    let fields = probe.lines().collect::<Vec<_>>();
    let [mac, boot, reported_mode] = fields.as_slice() else {
        bail!("Unexpected controller response")
    };
    ensure!(
        is_valid_mac(mac),
        "Controller reported invalid MAC address: {mac}"
    );
    ensure!(valid_boot_id(boot), "Invalid controller boot ID");
    let mode = Mode::from_probe(reported_mode)?;
    let root = mode.root();
    let state = format!("{root}/una-flash-{boot}");
    let release_hash = &release.sha256;
    let model = "Antminer Z15 family";
    let mut result = json!({"model":model, "host":host, "port":req.port, "mode":mode.name(),
                            "mac":mac, "boot_id":boot, "sha256":release_hash});
    let token = confirmation(&result, ssh.trust())?;
    result["confirmation"] = json!(token);
    if let Some(fp) = ssh.host_key_fingerprint() {
        result["host_key_fingerprint"] = json!(fp);
        result["host_key_mode"] = json!(if ssh.is_tofu() { "tofu" } else { "pinned" });
    }
    if req.action == Action::Status {
        let cmd = format!("test \"$(cat {state}/release)\" = {release_hash} && cat {state}/status");
        result["status"] = json!(output(ssh, &cmd, &[], 120)?);
        return Ok(result);
    }
    if req.action == Action::Install {
        ensure!(
            req.confirm.as_deref() == Some(&token),
            "Confirmation does not match this host, boot, or release; run check again"
        );
    }

    let mut random = [0; 12];
    getrandom::fill(&mut random)
        .map_err(|e| anyhow::anyhow!("Cannot allocate a staging identifier: {e}"))?;
    let work = format!("{root}/una-flash-stage-{}", hex::encode(random));
    let args = [
        mode.name(),
        mac,
        boot,
        KERNEL,
        &release.image,
        &release.partition,
        &release.recovery,
        release_hash,
        &work,
    ]
    .join(" ");
    let shell = "/bin/sh";
    let nohup = mode.nohup();
    let cleanup = cleanup_command(&work);
    let upload_helper =
        matches!(mode, Mode::Stock | Mode::Runtime) && EMBEDDED_MTD_HELPER.is_some();
    let staged = mode == Mode::Runtime || req.action == Action::Install || upload_helper;
    if staged {
        let ram = match mode {
            Mode::Stock => "grep -Eq ' /dev (devtmpfs|tmpfs) rw[, ]' /proc/mounts",
            _ => "grep -Eq ' /run tmpfs rw[, ]' /proc/mounts",
        };
        output(ssh, &format!("umask 077; {ram} && mkdir {work}"), &[], 120)?;
    }

    let preparation = (|| -> Result<()> {
        if let Some(helper) = EMBEDDED_MTD_HELPER.filter(|_| upload_helper) {
            output(
                ssh,
                &format!("cat > {work}/una-mtd-helper && chmod 700 {work}/una-mtd-helper"),
                helper,
                120,
            )?;
        }
        progress("Checking board, backup and firmware identity over SSH…");
        let cmd = format!("{shell} -s -- check {args}");
        let nand = output(ssh, &cmd, DEVICE_SCRIPT.as_bytes(), 240)?;
        ensure!(
            nand == "program" || nand == "reuse",
            "Unexpected NAND preflight result"
        );
        result["nand_action"] = json!(nand);
        if req.action == Action::Check {
            result["status"] = json!("ready");
            return Ok(());
        }
        let cmd = format!("{shell} -s -- snapshot {args}");
        let snapshot = ssh.run_raw(&cmd, DEVICE_SCRIPT.as_bytes(), Duration::from_secs(120))?;
        let copy = backup::save(&snapshot, &req.backup_dir, mac, boot, release_hash)?;
        result["removed_legacy_files"] = json!(copy.names);
        result["backup_dir"] = json!(copy.directory);
        if let Some(dir) = copy.directory {
            progress(&format!(
                "Legacy configuration backed up and verified in {}",
                dir.display()
            ));
        }
        let job = format!(
            "set -- install {args} {}\n{DEVICE_SCRIPT}",
            copy.pins.join(" ")
        );
        output(ssh, &format!("cat > {work}/job.sh"), job.as_bytes(), 120)?;
        if mode != Mode::Recovery && nand != "reuse" {
            progress("Transferring verified ramdisk to controller RAM…");
            output(
                ssh,
                &format!("cat > {work}/candidate.img"),
                &release.candidate,
                180,
            )?;
        }
        Ok(())
    })();
    if staged && (preparation.is_err() || req.action == Action::Check) {
        let cleaned = output(ssh, &cleanup, &[], 120);
        if let Err(e) = cleaned {
            if preparation.is_ok() {
                return Err(e.context("Could not remove temporary staging files"));
            }
            progress(&format!("Temporary staging cleanup also failed: {e}"));
        }
    }
    preparation?;
    if req.action == Action::Check {
        return Ok(result);
    }

    let nohup_resolve = if mode == Mode::Runtime {
        "NOHUP=$(command -v nohup 2>/dev/null || true); if [ -z \"$NOHUP\" ] || [ ! -x \"$NOHUP\" ]; then for cand in /usr/bin/nohup /bin/nohup /opt/una/service-tools/nohup /usr/bin/setsid /bin/setsid; do if [ -x \"$cand\" ]; then NOHUP=$cand; break; fi; done; fi"
            .to_owned()
    } else {
        format!("NOHUP={nohup}")
    };
    let launch = format!(
        "set -eu\numask 077\n{nohup_resolve}\n\
        if [ \"$(cat /proc/sys/kernel/random/boot_id)\" != {boot} ] || [ -z \"$NOHUP\" ] || [ ! -x \"$NOHUP\" ] || [ ! -x {shell} ]; then\n\
          {cleanup}\n echo 'Controller rebooted or launcher unavailable' >&2; exit 1\nfi\n\
        if ! mkdir {state}; then {cleanup}; echo 'Transaction already claimed; use UNA Flash Status' >&2; exit 1; fi\n\
        printf '%s\\n' {release_hash} > {state}/release\necho starting > {state}/status\n\
        \"$NOHUP\" {shell} {work}/job.sh </dev/null >{state}/log 2>&1 &\n\
        exit 0\n"
    );
    progress("Starting controller-side installation…");
    // After detach an SSH error can be ambiguous. Never remove the job or its backup here.
    output(ssh, &format!("{shell} -s"), launch.as_bytes(), 120)
        .context("Use UNA Flash Status to check the controller before retrying")?;
    wait_for_result(ssh, &state, release_hash, &mut progress)?;
    let nand = output(ssh, &format!("cat {state}/nand"), &[], 120)?;
    ensure!(
        nand == "program" || nand == "reuse",
        "Unexpected final NAND status"
    );
    result["nand_action"] = json!(nand);
    result["status"] = json!("verified");
    Ok(result)
}

pub(crate) const REBOOT_COMMAND: &str = "sh -c 'sync && (sleep 1; /sbin/reboot >/dev/null 2>&1 || /bin/busybox reboot >/dev/null 2>&1 || reboot >/dev/null 2>&1 || /bin/busybox reboot -f >/dev/null 2>&1) >/dev/null 2>&1 </dev/null &'";

fn is_reboot_disconnect_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("ssh channel closed before exit status")
        || msg.contains("channel closed")
        || msg.contains("connection closed")
        || msg.contains("connection reset")
        || msg.contains("broken pipe")
        || msg.contains("unexpected eof")
        || msg.contains("disconnect")
}

pub(crate) fn reboot_with_transport(transport: &mut impl Transport) -> Result<Value> {
    transport.ensure_connected()?;
    let disconnected = match transport.run_raw(REBOOT_COMMAND, &[], Duration::from_secs(10)) {
        Ok(_) => false,
        Err(err) if is_reboot_disconnect_error(&err) => true,
        Err(err) => return Err(err),
    };
    Ok(json!({
        "status": "reboot_sent",
        "disconnected": disconnected,
        "host_key_fingerprint": transport.host_key_fingerprint(),
        "host_key_mode": if transport.is_tofu() { "tofu" } else { "pinned" },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const TEST_MAC: &str = "02:00:00:00:00:01";
    const BOOT_ID: &str = "d90c415f-a263-4113-85b3-bfd3e6ee9b7c";

    struct Mock {
        probe: String,
        trust: String,
        commands: Vec<String>,
        stdin: Vec<Vec<u8>>,
        nand: &'static str,
        status: &'static str,
        snapshot: Vec<u8>,
    }
    impl Default for Mock {
        fn default() -> Self {
            Self {
                probe: format!("{TEST_MAC}\n{BOOT_ID}\nstock\n"),
                trust: digest(b"host key"),
                commands: Vec::new(),
                stdin: Vec::new(),
                nand: "program",
                status: "verified",
                snapshot: b".legacy_firmware_version 1\nvlegacy_firmware_cloud.conf -\nlegacy_firmware_pools.json -\n"
                    .to_vec(),
            }
        }
    }
    impl Transport for Mock {
        fn trust(&self) -> &str {
            &self.trust
        }
        fn run_raw(&mut self, command: &str, data: &[u8], _: Duration) -> Result<Vec<u8>> {
            self.commands.push(command.to_owned());
            self.stdin.push(data.to_vec());
            if command == PROBE {
                return Ok(self.probe.as_bytes().to_vec());
            }
            if command.contains(" -s -- check ") || command.ends_with("/nand") {
                return Ok(self.nand.as_bytes().into());
            }
            if command.contains(" -s -- snapshot ") {
                return Ok(self.snapshot.clone());
            }
            if command.ends_with("/status") {
                return Ok(self.status.as_bytes().into());
            }
            if command.starts_with("cat > ") && command.ends_with("job.sh") {
                assert!(data.starts_with(b"set -- install "));
                assert!(data.ends_with(DEVICE_SCRIPT.as_bytes()));
            }
            Ok(Vec::new())
        }
    }
    fn fixtures(root: &Path) -> (Request, Release) {
        let req = Request {
            action: Action::Check,
            host: "example.test".into(),
            port: 22,
            username: "root".into(),
            password: None,
            identity_file: Some("identity".into()),
            known_hosts: Some("known_hosts".into()),
            firmware: "release.zip".into(),
            sha256: digest(b"release"),
            confirm: None,
            backup_dir: root.to_owned(),
            passphrase: None,
            allow_unsigned_local: false,
        };
        let release = Release {
            sha256: req.sha256.clone(),
            recovery: digest(b"recovery"),
            image: digest(b"image"),
            partition: digest(b"partition"),
            candidate: b"image".to_vec(),
        };
        (req, release)
    }
    fn check(req: &Request, release: &Release, ssh: &mut Mock) -> String {
        let out = operate(req, &req.host, ssh, release, |_| {}).unwrap();
        assert_eq!(out["status"], "ready");
        out["confirmation"].as_str().unwrap().to_owned()
    }
    #[test]
    fn confirmation_binds_endpoint_boot_release_and_trust() {
        let directory = tempfile::tempdir().unwrap();
        let (mut req, mut release) = fixtures(directory.path());
        let mut ssh = Mock::default();
        let token = check(&req, &release, &mut ssh);
        assert_eq!(token.len(), 64);
        assert!(ssh.commands.iter().all(|s| !s.contains("snapshot")));
        req.confirm = Some(token);
        req.action = Action::Install;
        for change in ["host", "port", "boot", "release", "trust"] {
            let mut ssh = Mock::default();
            let mut req = req.clone();
            let original = release.sha256.clone();
            match change {
                "host" => req.host = "other.test".into(),
                "port" => req.port += 1,
                "boot" => ssh.probe = ssh.probe.replace("d90c415f", "11111111"),
                "release" => release.sha256 = digest(b"different"),
                _ => ssh.trust = digest(b"another host key"),
            }
            let err = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap_err();
            assert!(err.to_string().contains("Confirmation"));
            assert_eq!(ssh.commands, [PROBE]);
            release.sha256 = original;
        }
        assert!(confirmation(&json!("not-an-object"), "trust").is_err());
    }
    #[test]
    fn status_only_reads_state_for_this_release() {
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        req.action = Action::Status;
        let mut ssh = Mock::default();
        let out = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
        assert_eq!(out["status"], "verified");
        assert_eq!(ssh.commands.len(), 2);
        assert!(ssh.commands[1].contains(&release.sha256));
    }
    #[test]
    fn confirmed_install_backs_up_before_detaching_and_polls_verified() {
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        let mut ssh = Mock::default();
        req.confirm = Some(check(&req, &release, &mut ssh));
        req.action = Action::Install;
        let out = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
        assert_eq!(out["status"], "verified");
        assert_eq!(
            out["removed_legacy_files"],
            json!([".legacy_firmware_version"])
        );
        let copy = Path::new(out["backup_dir"].as_str().unwrap());
        assert_eq!(
            std::fs::read(copy.join(".legacy_firmware_version")).unwrap(),
            b"v"
        );
        let index = |s: &str| ssh.commands.iter().position(|v| v.contains(s)).unwrap();
        let write_index = |suffix: &str| {
            ssh.commands
                .iter()
                .position(|v| v.starts_with("cat > ") && v.ends_with(suffix))
                .unwrap()
        };
        let launch_index = ssh.commands.iter().position(|v| v == "/bin/sh -s").unwrap();
        assert!(index(" -s -- snapshot ") < write_index("/job.sh"));
        assert!(write_index("/candidate.img") < launch_index);
        let launch_script = std::str::from_utf8(&ssh.stdin[launch_index]).unwrap();
        assert!(launch_script.contains("job.sh"));
        assert!(launch_script.ends_with("\nexit 0\n"));
    }
    #[test]
    fn corrupt_snapshot_never_detaches_or_transfers_candidate() {
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        let mut ssh = Mock::default();
        req.confirm = Some(check(&req, &release, &mut ssh));
        req.action = Action::Install;
        ssh.snapshot.truncate(3);
        assert!(operate(&req, &req.host, &mut ssh, &release, |_| {}).is_err());
        assert!(ssh
            .commands
            .iter()
            .all(|s| !(s.starts_with("cat > ") && s.ends_with("/job.sh")) && s != "/bin/sh -s"));
        assert!(ssh.commands.last().unwrap().contains("rmdir"));
    }
    #[test]
    fn failed_detached_job_does_not_remove_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        let mut ssh = Mock::default();
        req.confirm = Some(check(&req, &release, &mut ssh));
        req.action = Action::Install;
        ssh.status = "restore_failed";
        assert!(operate(&req, &req.host, &mut ssh, &release, |_| {})
            .unwrap_err()
            .to_string()
            .contains("restore_failed"));
        assert!(ssh.commands.last().unwrap().ends_with("/status"));
    }
    #[test]
    fn invalid_boot_and_mac_prevent_staging() {
        let dir = tempfile::tempdir().unwrap();
        let (req, release) = fixtures(dir.path());
        for invalid in [
            format!("{TEST_MAC}\nunsafe;boot\nstock"),
            format!("other\n{BOOT_ID}\nstock"),
            format!("{TEST_MAC}\n{BOOT_ID}\nother"),
        ] {
            let mut ssh = Mock {
                probe: invalid,
                ..Mock::default()
            };
            assert!(operate(&req, &req.host, &mut ssh, &release, |_| {}).is_err());
            assert_eq!(ssh.commands, [PROBE]);
        }
    }

    #[test]
    fn accepts_arbitrary_valid_mac_in_stock_and_recovery_modes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        let other_mac = "aa:bb:cc:dd:ee:ff";

        for mode in ["stock", "installer"] {
            let mut ssh = Mock {
                probe: format!("{other_mac}\n{BOOT_ID}\n{mode}\n"),
                snapshot: b".legacy_firmware_version -\nlegacy_firmware_cloud.conf -\nlegacy_firmware_pools.json -\n"
                    .to_vec(),
                ..Mock::default()
            };
            req.action = Action::Check;
            req.confirm = None;
            let checked = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
            assert_eq!(checked["mac"], other_mac);
            assert_eq!(checked["status"], "ready");
            assert_eq!(checked["model"], "Antminer Z15 family");

            req.action = Action::Install;
            req.confirm = Some(checked["confirmation"].as_str().unwrap().to_owned());
            let installed = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
            assert_eq!(installed["status"], "verified");
            // Never upload a local backup.img (device dumps live mtd1 before erase).
            assert!(ssh.commands.iter().all(|c| !c.ends_with("/backup.img")));
            if mode == "stock" {
                assert!(ssh.commands.iter().any(|c| c.ends_with("/candidate.img")));
            }
        }

        // Uppercase/invalid MAC must still be rejected.
        let mut bad_ssh = Mock {
            probe: format!("AA:BB:CC:DD:EE:FF\n{BOOT_ID}\nstock\n"),
            ..Mock::default()
        };
        req.action = Action::Check;
        assert!(operate(&req, &req.host, &mut bad_ssh, &release, |_| {}).is_err());
        assert_eq!(bad_ssh.commands, [PROBE]);
    }

    #[test]
    fn runtime_uses_bin_sh_and_uploads_embedded_helper_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        let mac = "aa:bb:cc:dd:ee:ff";

        let mut ssh = Mock {
            probe: format!("{mac}\n{BOOT_ID}\nruntime\n"),
            snapshot: b".legacy_firmware_version -\nlegacy_firmware_cloud.conf -\nlegacy_firmware_pools.json -\n"
                .to_vec(),
            ..Mock::default()
        };
        req.action = Action::Check;
        let checked = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
        assert_eq!(checked["mode"], "runtime");
        assert!(ssh
            .commands
            .iter()
            .any(|c| c.starts_with("/bin/sh -s -- check ")));
        assert!(ssh
            .commands
            .iter()
            .all(|c| !c.contains("/opt/una/service-tools/sh")));
        if EMBEDDED_MTD_HELPER.is_some() {
            assert!(ssh
                .commands
                .iter()
                .any(|c| c.contains("/una-mtd-helper && chmod 700 ")));
            assert!(ssh
                .commands
                .iter()
                .any(|c| c.contains("/una-mtd-helper; rmdir ")));
        }

        req.action = Action::Install;
        req.confirm = Some(checked["confirmation"].as_str().unwrap().to_owned());
        let installed = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
        assert_eq!(installed["status"], "verified");
        assert!(ssh.commands.iter().any(|c| c.contains("/candidate.img")));
        assert!(ssh.commands.iter().all(|c| !c.ends_with("/backup.img")));
        assert!(ssh.commands.iter().zip(&ssh.stdin).any(|(c, d)| {
            c == "/bin/sh -s"
                && std::str::from_utf8(d).is_ok_and(|s| s.contains("command -v nohup"))
        }));
    }

    #[test]
    fn all_ssh_exec_commands_stay_well_below_dropbear_max_cmd_len() {
        const MAX_SAFE_CMD_LEN: usize = 512;
        let dir = tempfile::tempdir().unwrap();
        let (mut req, release) = fixtures(dir.path());
        let mac = "aa:bb:cc:dd:ee:ff";

        for mode in ["stock", "runtime", "installer"] {
            let mut ssh = Mock {
                probe: format!("{mac}\n{BOOT_ID}\n{mode}\n"),
                snapshot: b".legacy_firmware_version -\nlegacy_firmware_cloud.conf -\nlegacy_firmware_pools.json -\n"
                    .to_vec(),
                ..Mock::default()
            };
            req.action = Action::Check;
            req.confirm = None;
            let checked = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
            req.action = Action::Install;
            req.confirm = Some(checked["confirmation"].as_str().unwrap().to_owned());
            let installed = operate(&req, &req.host, &mut ssh, &release, |_| {}).unwrap();
            assert_eq!(installed["status"], "verified");

            for cmd in &ssh.commands {
                assert!(
                    cmd.len() < MAX_SAFE_CMD_LEN,
                    "SSH exec command in mode {mode} is {} bytes (limit {MAX_SAFE_CMD_LEN}): {cmd}",
                    cmd.len()
                );
            }
            let (launch_cmd, launch_stdin) = ssh
                .commands
                .iter()
                .zip(&ssh.stdin)
                .find(|(c, _)| *c == "/bin/sh -s")
                .expect("expected /bin/sh -s install launch");
            assert_eq!(launch_cmd, "/bin/sh -s");
            let script = std::str::from_utf8(launch_stdin).unwrap();
            assert!(script.contains("job.sh"));
            assert!(script.ends_with("\nexit 0\n"));
        }
        assert!(REBOOT_COMMAND.len() < MAX_SAFE_CMD_LEN);
    }

    struct RebootMock {
        connect_err: Option<String>,
        run_err: Option<String>,
        commands: Vec<String>,
    }

    impl Transport for RebootMock {
        fn trust(&self) -> &str {
            "SHA256:test"
        }

        fn host_key_fingerprint(&self) -> Option<&str> {
            Some("SHA256:test")
        }

        fn is_tofu(&self) -> bool {
            true
        }

        fn ensure_connected(&mut self) -> Result<()> {
            if let Some(ref msg) = self.connect_err {
                bail!("{msg}");
            }
            Ok(())
        }

        fn run_raw(&mut self, command: &str, _data: &[u8], _timeout: Duration) -> Result<Vec<u8>> {
            self.commands.push(command.to_owned());
            if let Some(ref msg) = self.run_err {
                bail!("{msg}");
            }
            Ok(Vec::new())
        }
    }

    #[test]
    fn reboot_succeeds_cleanly() {
        let mut mock = RebootMock {
            connect_err: None,
            run_err: None,
            commands: Vec::new(),
        };
        let res = reboot_with_transport(&mut mock).unwrap();
        assert_eq!(res["status"], "reboot_sent");
        assert_eq!(res["disconnected"], false);
        assert_eq!(res["host_key_mode"], "tofu");
        assert_eq!(mock.commands, vec![REBOOT_COMMAND]);
    }

    #[test]
    fn reboot_treats_eof_or_disconnect_as_success() {
        for msg in [
            "SSH channel closed before exit status",
            "connection reset by peer",
            "Broken pipe",
            "Unexpected EOF during read",
            "remote host disconnected",
        ] {
            let mut mock = RebootMock {
                connect_err: None,
                run_err: Some(msg.into()),
                commands: Vec::new(),
            };
            let res = reboot_with_transport(&mut mock).unwrap();
            assert_eq!(res["status"], "reboot_sent", "for error: {msg}");
            assert_eq!(res["disconnected"], true, "for error: {msg}");
            assert_eq!(mock.commands, vec![REBOOT_COMMAND]);
        }
    }

    #[test]
    fn reboot_surfaces_auth_host_key_and_command_errors() {
        let mut auth_mock = RebootMock {
            connect_err: Some("Controller rejected the SSH username or password".into()),
            run_err: None,
            commands: Vec::new(),
        };
        let err = reboot_with_transport(&mut auth_mock).unwrap_err();
        assert!(err.to_string().contains("rejected"));
        assert!(auth_mock.commands.is_empty());

        let mut hostkey_mock = RebootMock {
            connect_err: Some("SSH connection or host-key verification failed".into()),
            run_err: None,
            commands: Vec::new(),
        };
        let err = reboot_with_transport(&mut hostkey_mock).unwrap_err();
        assert!(err.to_string().contains("host-key"));
        assert!(hostkey_mock.commands.is_empty());

        let mut cmd_mock = RebootMock {
            connect_err: None,
            run_err: Some("Controller command failed (127): reboot: not found".into()),
            commands: Vec::new(),
        };
        let err = reboot_with_transport(&mut cmd_mock).unwrap_err();
        assert!(err.to_string().contains("127"));
        assert_eq!(cmd_mock.commands, vec![REBOOT_COMMAND]);
    }
}
