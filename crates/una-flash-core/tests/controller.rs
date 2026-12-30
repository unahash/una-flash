//! Exercise the actual on-controller transaction with ordinary temporary files.
#![cfg(target_os = "linux")]
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};
use tempfile::TempDir;

const MAC: &str = "02:00:00:00:00:01";
const BOOT: &str = "d90c415f-a263-4113-85b3-bfd3e6ee9b7c";
const CANDIDATE: &[u8] = b"candidate";
const PREVIOUS: &[u8] = b"previous";
const LEGACY_FILES: [&str; 3] = [
    ".legacy_firmware_version",
    "legacy_firmware_cloud.conf",
    "legacy_firmware_pools.json",
];

fn sha(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Stock,
    Runtime,
    Recovery,
}

struct Rig {
    root: TempDir,
    mode: Mode,
    script: String,
    pins: [String; 3],
}

impl Rig {
    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
    fn put(&self, name: &str, data: impl AsRef<[u8]>) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    fn cmd(&self, path: &str, body: &str) {
        self.put(path, format!("#!/bin/sh\nset -eu\n{body}\n"));
        fs::set_permissions(self.path(path), fs::Permissions::from_mode(0o700)).unwrap();
    }
    fn get(&self, path: &str) -> Vec<u8> {
        fs::read(self.path(path)).unwrap()
    }
    fn state(&self) -> String {
        format!(
            "{}/una-flash-{BOOT}",
            if self.mode == Mode::Stock {
                "dev"
            } else {
                "run"
            }
        )
    }
    fn script_override(mut self, script: String) -> Self {
        self.script = script;
        self
    }
    fn new(mode: Mode) -> Self {
        let mut rig = Self {
            root: tempfile::tempdir().unwrap(),
            mode,
            script: include_str!("../../../device.sh").to_owned(),
            pins: LEGACY_FILES.map(|_| "-".into()),
        };
        let root = rig.root.path().display().to_string();
        let mtd = "/dev/mtdblock2 /config jffs2 rw,nosuid,nodev,noexec 0 0";
        let mounts = if mode == Mode::Stock {
            "devtmpfs /dev devtmpfs rw,relatime 0 0"
        } else {
            "tmpfs /run tmpfs rw,relatime 0 0"
        };
        rig.put("proc/mounts", format!("{mounts}\n{mtd}\n"));
        rig.put("proc/sys/kernel/random/boot_id", BOOT);
        rig.put("sys/class/net/eth0/address", MAC);
        rig.put(
            "proc/mtd",
            "dev:    size   erasesize  name\nmtd0: 02800000 00020000 \"boot\"\nmtd1: 02000000 00020000 \"ramfs\"\nmtd4: 02000000 00020000 \"fallback\"\n",
        );
        rig.put("proc/cmdline", "root=/dev/ram");
        fs::create_dir_all(rig.path("config")).unwrap();
        rig.put(&format!("{}/release", rig.state()), sha(b"release"));
        for (mtd, data) in [
            ("mtd0", &b"boot"[..]),
            ("mtd1", PREVIOUS),
            ("mtd4", PREVIOUS),
        ] {
            rig.put(&format!("dev/{mtd}"), data);
            for (file, value) in [
                ("writesize", "2048"),
                ("erasesize", "131072"),
                ("bad_blocks", "0"),
                ("ecc_failures", "0"),
            ] {
                rig.put(&format!("sys/class/mtd/{mtd}/{file}"), value);
            }
        }
        rig.put("stage/candidate.img", CANDIDATE);
        rig.cmd("bin/uname", "echo armv7l");
        rig.cmd("bin/pidof", "exit 1");
        rig.cmd("bin/sync", ":");
        rig.cmd("usr/sbin/nanddump", "for last do :; done\ncat \"$last\"");
        rig.cmd(
            "usr/sbin/flash_erase",
            &format!("echo erase >> {root}/trace\n: > \"$1\""),
        );
        rig.cmd(
            "usr/sbin/nandwrite",
            &format!(
                "cp \"$5\" \"$4\"\nif [ -e {root}/inject ] && [ \"${{5##*/}}\" = candidate.img ]; then echo corrupt > \"$4\"; fi"
            ),
        );
        // Marker replacement avoids recursively remapping the temporary root under /tmp.
        for (old, new) in [
            ("/usr/sbin", "@ROOT@/usr/sbin"),
            ("/proc/", "@ROOT@/proc/"),
            ("/sys/class/", "@ROOT@/sys/class/"),
            ("/config/", "@ROOT@/config/"),
            ("cfg=/config\n", "cfg=@ROOT@/config\n"),
            ("/tmp/", "@ROOT@/tmp/"),
            ("/dev/$", "@ROOT@/dev/$"),
            ("/dev/mtd1", "@ROOT@/dev/mtd1"),
            ("root=/dev;", "root=@ROOT@/dev;"),
            ("root=/run;", "root=@ROOT@/run;"),
            ("/opt/una/", "@ROOT@/opt/una/"),
            ("/etc/una/", "@ROOT@/etc/una/"),
            ("/run/una/", "@ROOT@/run/una/"),
            ("/dev/mmcblk0p1", "@ROOT@/dev/mmcblk0p1"),
            ("[ -c ", "[ -f "),
            ("[ -b ", "[ -f "),
            ("PATH=/bin:", "PATH=@ROOT@/bin:/bin:"),
        ] {
            rig.script = rig.script.replace(old, new);
        }
        rig.script = rig.script.replace("@ROOT@", &root);
        match mode {
            Mode::Stock => {}
            Mode::Runtime => rig.runtime(),
            Mode::Recovery => rig.recovery(),
        }
        rig
    }
    fn runtime(&mut self) {
        self.put("etc/una/boot-mode", "runtime");
        self.cmd("opt/una/service-tools/debian/busybox", "exec \"$@\"");
        self.put("dev/mtd4", b"stock fallback");
    }
    fn recovery(&self) {
        let root = self.root.path().display();
        self.put("proc/cmdline", "root=/dev/ram una_clean_installer=1");
        self.put("etc/una/boot-mode", "installer");
        self.put("dev/mmcblk0p1", "");
        self.put("media/bin/uImage", "kernel");
        self.put("media/bin/uramdisk.image.gz", CANDIDATE);
        self.put("media/uramdisk.image.gz", "recovery");
        self.cmd(
            "opt/una/nand/lib/ld-linux-armhf.so.3",
            "shift 2\nexec \"$@\"",
        );
        self.cmd("opt/una/nand/openssl", "exec /usr/bin/openssl \"$@\"");
        fs::copy(
            self.path("usr/sbin/nanddump"),
            self.path("opt/una/nand/nanddump"),
        )
        .unwrap();
        self.cmd(
            "bin/mount",
            &format!("for dest do :; done\ncp -r {root}/media/. \"$dest\""),
        );
        self.cmd(
            "bin/umount",
            "rm \"$1/bin/uImage\" \"$1/bin/uramdisk.image.gz\" \"$1/uramdisk.image.gz\"\nrmdir \"$1/bin\"",
        );
        self.cmd(
            "opt/una/bin/una-nand",
            &format!(
                "echo \"$1\" >> {root}/trace\nif [ \"$1\" = install ]; then cp {root}/media/bin/uramdisk.image.gz {root}/dev/mtd1; fi"
            ),
        );
    }
    fn legacy_files(&mut self) {
        self.pins = LEGACY_FILES.map(|name| {
            self.put(&format!("config/{name}"), name);
            sha(name.as_bytes())
        });
        self.put("config/una/protected", "preserve");
    }
    fn call(&self, action: &str) -> Output {
        let script = self.path("test.sh");
        fs::write(&script, &self.script).unwrap();
        let mode = match self.mode {
            Mode::Stock => "stock",
            Mode::Runtime => "runtime",
            Mode::Recovery => "recovery",
        };
        Command::new("sh")
            .arg(script)
            .args([
                action,
                mode,
                MAC,
                BOOT,
                &sha(b"kernel"),
                &sha(CANDIDATE),
                &sha(CANDIDATE),
                &sha(b"recovery"),
                &sha(b"release"),
            ])
            .arg(self.path("stage"))
            .args(&self.pins)
            .output()
            .unwrap()
    }
    fn install(&self, expected: &str) {
        let result = self.call("install");
        let s = fs::read_to_string(self.path(&format!("{}/status", self.state()))).unwrap_or_else(
            |e| {
                panic!(
                    "No transaction status: {e}: {}",
                    String::from_utf8_lossy(&result.stderr)
                )
            },
        );
        assert_eq!(
            s.trim(),
            expected,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.status.success(), expected == "verified");
    }
}

#[test]
fn verified_programming_only_removes_backed_up_legacy_files() {
    let mut rig = Rig::new(Mode::Stock);
    rig.legacy_files();
    rig.install("verified");
    assert_eq!(rig.get("dev/mtd1"), CANDIDATE);
    assert_eq!(rig.get("trace"), b"erase\n");
    assert_eq!(rig.get("config/una/protected"), b"preserve");
    for name in LEGACY_FILES {
        assert!(!rig.path(&format!("config/{name}")).exists());
    }
}

#[test]
fn corrupt_readback_restores_previous_image_for_both_upgrade_paths() {
    for mode in [Mode::Stock, Mode::Runtime] {
        let mut rig = Rig::new(mode);
        rig.legacy_files();
        rig.put("inject", "");
        let fallback = rig.get("dev/mtd4");
        rig.install("restored");
        assert_eq!(rig.get("dev/mtd1"), PREVIOUS);
        assert_eq!(rig.get("dev/mtd4"), fallback);
        assert_eq!(rig.get("trace"), b"erase\nerase\n");
        for name in LEGACY_FILES {
            assert_eq!(rig.get(&format!("config/{name}")), name.as_bytes());
        }
    }
}

#[test]
fn failed_rollback_keeps_staged_backup() {
    let rig = Rig::new(Mode::Stock);
    rig.cmd("bin/sync", "exit 1");
    rig.install("restore_failed");
    assert_eq!(rig.get("stage/backup.img"), PREVIOUS);
}

#[test]
fn unhealthy_ecc_prevents_writes() {
    let rig = Rig::new(Mode::Stock);
    rig.put("sys/class/mtd/mtd1/ecc_failures", "1");
    rig.install("preflight_failed");
    assert!(!rig.path("trace").exists());
}

#[test]
fn changed_or_symlink_legacy_file_prevents_cleanup() {
    for link in [false, true] {
        let mut rig = Rig::new(Mode::Stock);
        rig.legacy_files();
        let p = rig.path("config/legacy_firmware_cloud.conf");
        if link {
            fs::remove_file(&p).unwrap();
            symlink(rig.path("config/una/protected"), p).unwrap();
        } else {
            fs::write(p, b"changed").unwrap();
        }
        rig.install("cleanup_failed");
        assert_eq!(rig.get("config/una/protected"), b"preserve");
        assert!(LEGACY_FILES
            .iter()
            .all(|n| rig.path(&format!("config/{n}")).exists()));
    }
}

#[test]
fn matching_runtime_does_not_erase_primary() {
    let mut rig = Rig::new(Mode::Runtime);
    rig.legacy_files();
    rig.put("dev/mtd1", CANDIDATE);
    rig.install("verified");
    assert!(!rig.path("trace").exists());
    assert_eq!(rig.get(&format!("{}/nand", rig.state())), b"reuse\n");
}

#[test]
fn recovery_delegates_to_the_installer() {
    let rig = Rig::new(Mode::Recovery);
    rig.install("verified");
    assert_eq!(rig.get("trace"), b"backup\ninstall\n");
}

#[test]
fn recovery_uses_temporary_readonly_mount_for_snapshot() {
    let mut rig = Rig::new(Mode::Recovery);
    rig.legacy_files();
    rig.put("proc/mounts", "tmpfs /run tmpfs rw,relatime 0 0");
    let root = rig.root.path().display();
    rig.cmd(
        "bin/mount",
        &format!(
            "test \"$4\" = ro,nosuid,nodev,noexec\nfor dest do :; done\ncp -a {root}/config/. \"$dest\""
        ),
    );
    rig.cmd(
        "bin/umount",
        "rm \"$1/.legacy_firmware_version\" \"$1/legacy_firmware_cloud.conf\" \"$1/legacy_firmware_pools.json\" \"$1/una/protected\"\nrmdir \"$1/una\"",
    );
    let output = rig.call("snapshot");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8(output.stdout)
        .unwrap()
        .contains("legacy_firmware_cloud.conf 26\nlegacy_firmware_cloud.conf"));
    assert!(fs::read_dir(rig.path("run")).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with("una-flash-config-")));
}

#[test]
fn stock_mode_stops_miner_backs_up_live_mtd1_and_rolls_back() {
    let setup_stock = || {
        let rig = Rig::new(Mode::Stock);
        let flag = rig.path("miner_running");
        fs::write(&flag, "1").unwrap();
        rig.cmd(
            "bin/pidof",
            &format!(
                "if [ -f {} ]; then echo 4242; exit 0; fi\nexit 1",
                flag.display()
            ),
        );
        rig.cmd(
            "bin/killall",
            &format!(
                "echo killall >> {}/trace\nrm -f {}",
                rig.root.path().display(),
                flag.display()
            ),
        );
        let script = rig.script.replace(
            "killall \"$@\"",
            &format!("{}/bin/killall \"$@\"", rig.root.path().display()),
        );
        rig.script_override(script)
    };

    // 1. Check warns about running miner without aborting or modifying NAND.
    let rig = setup_stock();
    fs::remove_dir_all(rig.path(&rig.state())).unwrap();
    let check_out = rig.call("check");
    assert!(
        check_out.status.success(),
        "{}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&check_out.stdout).trim(), "program");
    assert!(String::from_utf8_lossy(&check_out.stderr).contains("Warning: stock miner is running"));
    assert!(!rig.path("trace").exists());

    // 2. Install stops miner, dumps live mtd1 backup, erases & writes candidate, verifies readback.
    rig.put(&format!("{}/release", rig.state()), sha(b"release"));
    rig.install("verified");
    assert_eq!(rig.get("dev/mtd1"), CANDIDATE);
    assert_eq!(rig.get("trace"), b"killall\nerase\n");

    // 3. Corrupt readback automatically restores dumped live mtd1 backup.
    let rig_rb = setup_stock();
    rig_rb.put("inject", "");
    rig_rb.install("restored");
    assert_eq!(rig_rb.get("dev/mtd1"), PREVIOUS);
    assert_eq!(rig_rb.get("trace"), b"killall\nerase\nerase\n");
}

#[test]
fn runtime_without_mtd_tools_returns_actionable_error() {
    let rig = Rig::new(Mode::Runtime);
    fs::remove_dir_all(rig.path(&rig.state())).unwrap();
    for bin in [
        "usr/sbin/nanddump",
        "usr/sbin/flash_erase",
        "usr/sbin/nandwrite",
    ] {
        let _ = fs::remove_file(rig.path(bin));
    }
    let out = rig.call("check");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("OTA") || stderr.contains("recovery SD"),
        "expected actionable OTA/SD guidance, got: {stderr}"
    );
}

#[test]
fn runtime_with_embedded_mtd_helper_flashes_and_handles_rollback() {
    let setup = |flash_exit: i32| {
        let rig = Rig::new(Mode::Runtime);
        let root = rig.root.path().display().to_string();
        for bin in [
            "usr/sbin/nanddump",
            "usr/sbin/flash_erase",
            "usr/sbin/nandwrite",
            "opt/una/service-tools/debian/busybox",
        ] {
            let _ = fs::remove_file(rig.path(bin));
        }
        rig.put(
            "config/una/board-support/expected-boot.json",
            "{\"stale\":true}",
        );
        let flag = rig.path("runtime_running");
        fs::write(&flag, "1").unwrap();
        rig.cmd(
            "bin/pidof",
            &format!(
                "if [ -f {} ]; then echo 5150; exit 0; fi\nexit 1",
                flag.display()
            ),
        );
        rig.cmd(
            "bin/killall",
            &format!("echo killall >> {root}/trace\nrm -f {}", flag.display()),
        );
        rig.cmd(
            "stage/una-mtd-helper",
            &format!(
                r#"cmd=$1; shift
case "$cmd" in
  check-geometry) echo ok ;;
  sha256) sha256sum "$1" | awk '{{print $1}}' ;;
  dump)
    echo dump >> {root}/trace
    cp "$1" "$3"
    sha256sum "$3" | awk '{{print $1}}'
    ;;
  flash)
    echo "flash:{flash_exit}" >> {root}/trace
    if [ "{flash_exit}" = "0" ]; then
      cp "$2" "$1"
    fi
    exit {flash_exit}
    ;;
  *) exit 1 ;;
esac"#
            ),
        );
        let script = rig
            .script
            .replace("killall \"$@\"", &format!("{root}/bin/killall \"$@\""));
        rig.script_override(script)
    };

    // 1. Check succeeds without system NAND tools and warns about active runtime service.
    let rig = setup(0);
    fs::remove_dir_all(rig.path(&rig.state())).unwrap();
    let chk = rig.call("check");
    assert!(
        chk.status.success(),
        "{}",
        String::from_utf8_lossy(&chk.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&chk.stdout).trim(), "program");
    assert!(String::from_utf8_lossy(&chk.stderr).contains("UNA OS service is running"));

    // 2. Install stops runtime service, dumps & flashes mtd1, deletes stale expected-boot.json, cleans up helper.
    rig.put(&format!("{}/release", rig.state()), sha(b"release"));
    rig.install("verified");
    assert_eq!(rig.get("dev/mtd1"), CANDIDATE);
    assert_eq!(rig.get("trace"), b"killall\ndump\nflash:0\n");
    assert!(!rig
        .path("config/una/board-support/expected-boot.json")
        .exists());
    assert!(!rig.path("stage/una-mtd-helper").exists());

    // 3. Helper exit code 10 -> status is restored.
    let rig_r = setup(10);
    rig_r.install("restored");

    // 4. Helper exit code 11 -> status is restore_failed and backup + helper stay preserved.
    let rig_f = setup(11);
    rig_f.install("restore_failed");
    assert!(rig_f.path("stage/backup.img").exists());
    assert!(rig_f.path("stage/una-mtd-helper").exists());
}
