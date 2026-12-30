use crate::model::{Form, Operation};
use anyhow::{Context, Result};
use serde_json::Value;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::path::Path;
use std::path::PathBuf;
use una_flash_core::{Action, Request};

pub fn run(
    op: Operation,
    form: Form,
    token: Option<String>,
    mut progress: impl FnMut(&str) + Send,
) -> Result<Value> {
    let req = build_request(op, &form, token)?;
    let result = una_flash_core::execute(&req, |stage| progress(stage))?;
    Ok(serde_json::to_value(result)?)
}

pub fn reboot(form: Form) -> Result<Value> {
    let req = build_connection_request(Action::Status, &form, None)?;
    una_flash_core::reboot_controller(&req)
}

fn default_backup_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(local).join("una-flash").join("backups");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            return PathBuf::from(profile)
                .join(".local")
                .join("state")
                .join("una-flash")
                .join("backups");
        }
        std::env::temp_dir().join("una-flash-backups")
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("una-flash")
                .join("backups");
        }
        std::env::temp_dir().join("una-flash-backups")
    }
}

fn build_request(op: Operation, form: &Form, token: Option<String>) -> Result<Request> {
    let action = match op {
        Operation::Check => Action::Check,
        Operation::Install => Action::Install,
        Operation::Status => Action::Status,
    };
    build_connection_request(action, form, token)
}

fn build_connection_request(action: Action, form: &Form, token: Option<String>) -> Result<Request> {
    let port = form
        .port
        .trim()
        .parse::<u16>()
        .context("Invalid SSH port")?;
    let backup_dir = match action {
        Action::Install => default_backup_dir(),
        Action::Check | Action::Status => PathBuf::new(),
    };
    let has_key = !form.identity.location.trim().is_empty();
    let (identity_file, passphrase, password) = if has_key {
        (
            Some(PathBuf::from(form.identity.location.trim())),
            (!form.passphrase.is_empty()).then(|| form.passphrase.as_str().to_owned()),
            None,
        )
    } else {
        (
            None,
            None,
            (!form.password.is_empty()).then(|| form.password.as_str().to_owned()),
        )
    };
    let known_hosts = (!form.known_hosts.location.trim().is_empty())
        .then(|| PathBuf::from(form.known_hosts.location.trim()));
    Ok(Request {
        action,
        host: form.host.trim().to_owned(),
        port,
        username: form.username.trim().to_owned(),
        password,
        identity_file,
        known_hosts,
        firmware: PathBuf::from(form.firmware.location.trim()),
        sha256: form.sha256.trim().to_owned(),
        confirm: token,
        backup_dir,
        passphrase,
        allow_unsigned_local: form.allow_unsigned_local,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickPlace {
    pub label: String,
    pub path: PathBuf,
    pub external: bool,
}

fn user_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

fn push_unique_place(places: &mut Vec<QuickPlace>, label: String, path: PathBuf, external: bool) {
    if !path.is_dir() {
        return;
    }
    let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if places.iter().any(|existing| {
        let existing_key =
            std::fs::canonicalize(&existing.path).unwrap_or_else(|_| existing.path.clone());
        existing_key == key
    }) {
        return;
    }
    places.push(QuickPlace {
        label,
        path,
        external,
    });
}

fn append_standard_places(places: &mut Vec<QuickPlace>, home: Option<&PathBuf>) {
    if let Some(home) = home {
        push_unique_place(places, "Home".into(), home.clone(), false);
        push_unique_place(places, "Downloads".into(), home.join("Downloads"), false);
        push_unique_place(places, "Desktop".into(), home.join("Desktop"), false);
    }
}

#[cfg(target_os = "windows")]
fn windows_is_removable_drive(root: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    const DRIVE_REMOVABLE: u32 = 2;
    extern "system" {
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
    }
    let wide: Vec<u16> = root
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 path string.
    unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_REMOVABLE }
}

#[cfg(target_os = "macos")]
fn macos_volume_is_removable(path: &Path) -> bool {
    let Ok(output) = std::process::Command::new("diskutil")
        .args(["info", &path.to_string_lossy()])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let info = String::from_utf8_lossy(&output.stdout);
    let is_removable = info.lines().any(|l| {
        let lower = l.to_ascii_lowercase();
        (lower.contains("removable media:") && lower.contains("removable"))
            || (lower.contains("device location:") && lower.contains("external"))
            || (lower.contains("protocol:")
                && (lower.contains("usb") || lower.contains("secure digital")))
    });
    let is_fat = info.lines().any(|l| {
        let lower = l.to_ascii_lowercase();
        lower.contains("type (bundle):")
            && (lower.contains("msdos") || lower.contains("fat") || lower.contains("exfat"))
    });
    is_removable || is_fat
}

#[cfg(any(target_os = "linux", test))]
fn unescape_proc_mount_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let oct = &bytes[i + 1..i + 4];
            if oct.iter().all(|b| (b'0'..=b'7').contains(b)) {
                let val = ((oct[0] - b'0') << 6) | ((oct[1] - b'0') << 3) | (oct[2] - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(any(target_os = "linux", test))]
fn linux_base_block_device(dev: &str) -> Option<String> {
    let name = dev.strip_prefix("/dev/")?;
    if name.starts_with("mmcblk") || name.starts_with("nvme") {
        let base = match name.rfind('p') {
            Some(idx)
                if idx > 0
                    && !name[idx + 1..].is_empty()
                    && name[idx + 1..].bytes().all(|b| b.is_ascii_digit()) =>
            {
                &name[..idx]
            }
            _ => name,
        };
        return Some(base.to_owned());
    }
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.is_empty() || trimmed.contains('/') {
        return None;
    }
    Some(trimmed.to_owned())
}

#[cfg(target_os = "linux")]
fn linux_block_device_is_removable(dev: &str) -> bool {
    let Some(base) = linux_base_block_device(dev) else {
        return false;
    };
    let rem_path = PathBuf::from(format!("/sys/block/{base}/removable"));
    if std::fs::read_to_string(&rem_path)
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
    {
        return true;
    }
    if base.starts_with("mmcblk") {
        let type_path = PathBuf::from(format!("/sys/block/{base}/device/type"));
        if std::fs::read_to_string(&type_path)
            .map(|s| s.trim().eq_ignore_ascii_case("sd"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_removable_mounts<F>(mounts: &str, mut is_removable_dev: F) -> Vec<(String, PathBuf)>
where
    F: FnMut(&str) -> bool,
{
    let mut found = Vec::new();
    for line in mounts.lines() {
        let mut parts = line.split_whitespace();
        let (Some(dev), Some(raw_mount), Some(fstype)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if !dev.starts_with("/dev/") {
            continue;
        }
        let mount_str = unescape_proc_mount_field(raw_mount);
        let mount_path = PathBuf::from(&mount_str);
        // Never treat root, EFI/boot partitions, or system mounts as removable SD cards.
        if mount_str == "/"
            || mount_str == "/boot"
            || mount_str.starts_with("/boot/")
            || mount_str == "/efi"
            || mount_str.starts_with("/efi/")
            || mount_str == "/home"
            || mount_str.starts_with("/sys")
            || mount_str.starts_with("/proc")
            || mount_str.starts_with("/dev")
        {
            continue;
        }
        let is_fat = matches!(
            fstype.to_ascii_lowercase().as_str(),
            "vfat" | "fat32" | "msdos" | "exfat"
        );
        let dev_removable = is_removable_dev(dev);
        let under_media = mount_str.starts_with("/media/") || mount_str.starts_with("/run/media/");
        if dev_removable || (is_fat && under_media) {
            let label = mount_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| mount_str.clone());
            found.push((label, mount_path));
        }
    }
    found.sort_by_key(|(a, _)| a.to_ascii_lowercase());
    found
}

pub fn quick_places() -> Vec<QuickPlace> {
    let mut places = Vec::new();
    let home = user_home();

    #[cfg(target_os = "windows")]
    {
        for ch in 'A'..='Z' {
            let root = PathBuf::from(format!("{ch}:\\"));
            if root.is_dir() {
                let removable = windows_is_removable_drive(&root);
                if removable || ch == 'C' {
                    push_unique_place(&mut places, format!("{ch}:\\"), root, removable);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let root_canon = std::fs::canonicalize("/").ok();
        if let Ok(read) = std::fs::read_dir("/Volumes") {
            let mut vols: Vec<_> = read
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let path = e.path();
                    if !path.is_dir() {
                        return None;
                    }
                    let name = e.file_name().to_string_lossy().into_owned();
                    if matches!(
                        name.as_str(),
                        "Macintosh HD" | "Preboot" | "Recovery" | "VM"
                    ) {
                        return None;
                    }
                    if let (Some(root_c), Ok(vol_c)) = (&root_canon, std::fs::canonicalize(&path)) {
                        if &vol_c == root_c {
                            return None;
                        }
                    }
                    if !macos_volume_is_removable(&path) {
                        return None;
                    }
                    Some((name, path))
                })
                .collect();
            vols.sort_by(|(a, _), (b, _)| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
            for (name, path) in vols {
                push_unique_place(&mut places, name, path, true);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(mounts) = std::fs::read_to_string("/proc/mounts") {
            for (label, path) in
                parse_linux_removable_mounts(&mounts, linux_block_device_is_removable)
            {
                push_unique_place(&mut places, label, path, true);
            }
        }
    }

    append_standard_places(&mut places, home.as_ref());
    places
}

pub fn should_hide_entry(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "$recycle.bin"
            | "system volume information"
            | "recovery"
            | "config.msi"
            | "msocache"
            | "perflogs"
    )
}

pub struct Picker {
    pub directory: PathBuf,
    pub location: String,
    pub entries: Vec<(PathBuf, bool, Option<u64>)>,
    pub error: String,
    pub show_hidden: bool,
    pub places: Vec<QuickPlace>,
    pub sd_mode: bool,
    pub allow_non_empty: bool,
}

impl Picker {
    fn from_dir(
        directory: PathBuf,
        show_hidden: bool,
        places: Vec<QuickPlace>,
        sd_mode: bool,
    ) -> Self {
        let mut picker = Self {
            directory: PathBuf::new(),
            location: String::new(),
            entries: Vec::new(),
            error: String::new(),
            show_hidden,
            places,
            sd_mode,
            allow_non_empty: false,
        };
        if !directory.as_os_str().is_empty() {
            picker.open(directory);
        }
        picker
    }

    fn from_sd_places(places: Vec<QuickPlace>) -> Self {
        let removable: Vec<QuickPlace> = places.into_iter().filter(|p| p.external).collect();
        // Never fall back to $HOME or cwd if no removable SD volume is detected.
        let directory = removable
            .first()
            .map(|p| p.path.clone())
            .unwrap_or_default();
        Self::from_dir(directory, false, removable, true)
    }

    pub fn new_for_sd() -> Self {
        Self::from_sd_places(quick_places())
    }

    pub fn new_for_slot(selected: &str, slot: crate::model::FileSlot) -> Self {
        use crate::model::FileSlot;
        let places = quick_places();
        let home = user_home();
        let cwd = std::env::current_dir().unwrap_or_default();
        let trimmed = selected.trim();
        let path = PathBuf::from(trimmed);
        let is_ssh_slot = matches!(slot, FileSlot::Identity | FileSlot::HostKeys);

        let directory = if !trimmed.is_empty() && path.is_dir() {
            path.clone()
        } else if !trimmed.is_empty() && path.parent().is_some_and(|p| p.is_dir()) {
            path.parent().unwrap().to_path_buf()
        } else if is_ssh_slot {
            home.as_ref()
                .map(|h| h.join(".ssh"))
                .filter(|p| p.is_dir())
                .or(home)
                .unwrap_or(cwd)
        } else {
            home.as_ref()
                .map(|h| h.join("Downloads"))
                .filter(|p| p.is_dir())
                .or(home)
                .unwrap_or(cwd)
        };

        let mut picker = Self::from_dir(directory, is_ssh_slot, places, false);
        if !trimmed.is_empty() && path.is_file() {
            picker.location = path.to_string_lossy().into_owned();
        }
        picker
    }

    pub fn refresh_places(&mut self) {
        let all = quick_places();
        if self.sd_mode {
            self.places = all.into_iter().filter(|p| p.external).collect();
            if self.directory.as_os_str().is_empty() {
                if let Some(first) = self.places.first().map(|p| p.path.clone()) {
                    self.open(first);
                }
                return;
            }
        } else {
            self.places = all;
        }
        let directory = self.directory.clone();
        if !directory.as_os_str().is_empty() {
            self.open(directory);
        }
    }

    pub fn open(&mut self, directory: PathBuf) {
        self.error.clear();
        match std::fs::read_dir(&directory) {
            Ok(dir) => {
                let mut entries: Vec<_> = dir
                    .filter_map(Result::ok)
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if !self.show_hidden && should_hide_entry(&name) {
                            return None;
                        }
                        let path = e.path();
                        if path.is_dir() {
                            Some((path, true, None))
                        } else if path.is_file() {
                            let size = std::fs::metadata(&path).ok().map(|m| m.len());
                            Some((path, false, size))
                        } else {
                            None
                        }
                    })
                    .collect();
                entries.sort_by(|(a, ad, _), (b, bd, _)| {
                    let an = a.file_name().unwrap_or_default().to_string_lossy();
                    let bn = b.file_name().unwrap_or_default().to_string_lossy();
                    bd.cmp(ad)
                        .then_with(|| an.to_ascii_lowercase().cmp(&bn.to_ascii_lowercase()))
                        .then_with(|| an.cmp(&bn))
                });
                self.location = directory.to_string_lossy().into_owned();
                self.directory = directory;
                self.entries = entries;
            }
            Err(err) => self.error = err.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Document;
    use zeroize::Zeroizing;

    #[test]
    fn build_request_password_tofu_login() {
        let form = Form {
            host: " 192.168.1.50 ".into(),
            port: " 2222 ".into(),
            username: " root ".into(),
            password: Zeroizing::new("ssh-pass-secret".into()),
            passphrase: Zeroizing::new("ignored-without-key".into()),
            firmware: Document {
                location: " /tmp/fw.zip ".into(),
                label: "fw.zip".into(),
            },
            sha256: " abcdef ".into(),
            ..Form::default()
        };
        let req = build_request(Operation::Check, &form, None).unwrap();
        assert_eq!(req.action, Action::Check);
        assert_eq!(req.host, "192.168.1.50");
        assert_eq!(req.port, 2222);
        assert_eq!(req.username, "root");
        assert_eq!(req.password.as_deref(), Some("ssh-pass-secret"));
        assert!(req.identity_file.is_none());
        assert!(req.passphrase.is_none());
        assert!(req.known_hosts.is_none());
        assert_eq!(req.firmware, PathBuf::from("/tmp/fw.zip"));
        assert_eq!(req.sha256, "abcdef");
        assert!(req.confirm.is_none());
        assert!(req.backup_dir.as_os_str().is_empty());
        assert!(!req.allow_unsigned_local);
    }

    #[test]
    fn build_request_key_passphrase_and_known_hosts() {
        let form = Form {
            host: "10.0.0.2".into(),
            port: "22".into(),
            username: "root".into(),
            password: Zeroizing::new("ignored-with-key".into()),
            identity: Document {
                location: " /tmp/id_ed25519 ".into(),
                label: "id_ed25519".into(),
            },
            passphrase: Zeroizing::new("test secret".into()),
            known_hosts: Document {
                location: " /tmp/known_hosts ".into(),
                label: "known_hosts".into(),
            },
            allow_unsigned_local: true,
            ..Form::default()
        };
        let req = build_request(Operation::Status, &form, None).unwrap();
        assert_eq!(req.action, Action::Status);
        assert_eq!(req.identity_file, Some(PathBuf::from("/tmp/id_ed25519")));
        assert_eq!(req.passphrase.as_deref(), Some("test secret"));
        assert!(req.password.is_none());
        assert_eq!(req.known_hosts, Some(PathBuf::from("/tmp/known_hosts")));
        assert!(req.backup_dir.as_os_str().is_empty());
        assert!(req.allow_unsigned_local);
    }

    #[test]
    fn build_request_install_resolves_backup_dir_and_rejects_bad_port() {
        let form = Form {
            host: "10.0.0.2".into(),
            port: "22".into(),
            username: "root".into(),
            ..Form::default()
        };
        let req = build_request(Operation::Install, &form, Some("bound".into())).unwrap();
        assert_eq!(req.action, Action::Install);
        assert_eq!(req.confirm.as_deref(), Some("bound"));
        assert_eq!(req.backup_dir, default_backup_dir());
        assert!(!req.backup_dir.as_os_str().is_empty());

        let bad_form = Form {
            port: "not-a-port".into(),
            ..form
        };
        assert!(build_request(Operation::Install, &bad_form, None).is_err());
    }

    #[test]
    fn should_hide_entry_filters_dotfiles_and_windows_clutter() {
        assert!(should_hide_entry(".ssh"));
        assert!(should_hide_entry(".agent-browser"));
        assert!(should_hide_entry(".cache"));
        assert!(should_hide_entry("$RECYCLE.BIN"));
        assert!(should_hide_entry("$recycle.bin"));
        assert!(should_hide_entry("System Volume Information"));
        assert!(should_hide_entry("RECOVERY"));
        assert!(should_hide_entry("Config.Msi"));
        assert!(should_hide_entry("MSOCache"));
        assert!(should_hide_entry("PerfLogs"));
        assert!(!should_hide_entry("Downloads"));
        assert!(!should_hide_entry("firmware.zip"));
        assert!(!should_hide_entry("id_ed25519"));
    }

    #[test]
    fn sd_picker_never_defaults_to_home_when_no_removable_drive_found() {
        let home_only = vec![QuickPlace {
            label: "Home".into(),
            path: PathBuf::from("/home/example"),
            external: false,
        }];
        let picker = Picker::from_sd_places(home_only);
        assert!(picker.sd_mode);
        assert!(picker.directory.as_os_str().is_empty());
        assert!(picker.location.is_empty());
        assert!(picker.places.is_empty());
    }

    #[test]
    fn linux_proc_mounts_filters_system_and_fixed_mounts() {
        let sample = "\
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/dev/nvme0n1p1 /boot/efi vfat rw,relatime 0 0
/dev/sda1 /mnt/internal ext4 rw,relatime 0 0
/dev/sdb1 /media/alice/UNA\\040SD vfat rw,nosuid,nodev 0 0
/dev/mmcblk0p1 /run/media/alice/Z15_BOOT vfat rw,nosuid,nodev 0 0
";
        let found = parse_linux_removable_mounts(sample, |dev| dev == "/dev/sdb1");
        assert_eq!(
            found,
            vec![
                ("UNA SD".into(), PathBuf::from("/media/alice/UNA SD")),
                (
                    "Z15_BOOT".into(),
                    PathBuf::from("/run/media/alice/Z15_BOOT")
                ),
            ]
        );
        assert_eq!(linux_base_block_device("/dev/sdb1").as_deref(), Some("sdb"));
        assert_eq!(
            linux_base_block_device("/dev/mmcblk0p1").as_deref(),
            Some("mmcblk0")
        );
    }

    #[test]
    fn picker_filters_hidden_sorts_entries_and_populates_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("zebra")).unwrap();
        std::fs::create_dir(root.join("Alpha")).unwrap();
        std::fs::create_dir(root.join(".hidden_dir")).unwrap();
        std::fs::create_dir(root.join("System Volume Information")).unwrap();
        std::fs::write(root.join("note.txt"), b"hello").unwrap();
        std::fs::write(root.join("Archive.zip"), vec![0u8; 42]).unwrap();
        std::fs::write(root.join(".secret"), b"x").unwrap();

        let mut picker = Picker::from_dir(root.to_path_buf(), false, Vec::new(), false);
        let names: Vec<_> = picker
            .entries
            .iter()
            .map(|(p, d, s)| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    *d,
                    *s,
                )
            })
            .collect();
        assert_eq!(
            names,
            vec![
                ("Alpha".into(), true, None),
                ("zebra".into(), true, None),
                ("Archive.zip".into(), false, Some(42)),
                ("note.txt".into(), false, Some(5)),
            ]
        );

        picker.show_hidden = true;
        picker.open(root.to_path_buf());
        let hidden_names: Vec<_> = picker
            .entries
            .iter()
            .map(|(p, _, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(hidden_names.contains(&".hidden_dir".into()));
        assert!(hidden_names.contains(&".secret".into()));
        assert!(hidden_names.contains(&"System Volume Information".into()));
        assert_eq!(picker.entries.len(), 7);
    }
}
