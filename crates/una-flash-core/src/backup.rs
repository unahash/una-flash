use crate::digest;
use anyhow::{ensure, Context, Result};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FILES: [&str; 3] = [
    ".legacy_firmware_version",
    "legacy_firmware_cloud.conf",
    "legacy_firmware_pools.json",
];
const MAX_FILE: usize = 1024 * 1024;

pub(crate) struct Backup {
    pub pins: Vec<String>,
    pub directory: Option<PathBuf>,
    pub names: Vec<&'static str>,
}

type Record<'a> = (&'static str, Option<&'a [u8]>);

/// Parse all three length-prefixed binary fields before creating any files.
fn records(mut wire: &[u8]) -> Result<Vec<Record<'_>>> {
    let mut result = Vec::with_capacity(FILES.len());
    for name in FILES {
        let newline = wire
            .iter()
            .take(100)
            .position(|v| *v == b'\n')
            .context("Incomplete vendor snapshot header")?;
        let (header, tail) = wire.split_at(newline + 1);
        let size = std::str::from_utf8(&header[..newline])?
            .strip_prefix(name)
            .and_then(|s| s.strip_prefix(' '))
            .context("Unexpected vendor snapshot record")?;
        wire = tail;
        if size == "-" {
            result.push((name, None));
            continue;
        }
        ensure!(
            (1..=7).contains(&size.len()) && size.bytes().all(|v| v.is_ascii_digit()),
            "Invalid size for {name}"
        );
        let length: usize = size.parse()?;
        ensure!(
            length <= MAX_FILE && length <= wire.len(),
            "Invalid payload for {name}"
        );
        let (data, rest) = wire.split_at(length);
        wire = rest;
        result.push((name, Some(data)));
    }
    ensure!(wire.is_empty(), "Unexpected bytes in vendor snapshot");
    Ok(result)
}

fn store(path: &Path, data: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    ensure!(fs::read(path)? == data, "Local backup readback failed");
    Ok(())
}

pub(crate) fn save(
    wire: &[u8],
    parent: &Path,
    mac: &str,
    boot: &str,
    sha256: &str,
) -> Result<Backup> {
    let fields = records(wire)?;
    let names: Vec<_> = fields
        .iter()
        .filter_map(|(name, data)| data.map(|_| *name))
        .collect();
    let pins: Vec<_> = fields
        .iter()
        .map(|(_, data)| data.map(digest).unwrap_or_else(|| "-".into()))
        .collect();
    if names.is_empty() {
        return Ok(Backup {
            pins,
            directory: None,
            names,
        });
    }

    let mut create = fs::DirBuilder::new();
    create.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        create.mode(0o700);
    }
    create
        .create(parent)
        .context("Cannot create the vendor backup directory")?;
    let parent = fs::canonicalize(parent)?;
    let mut builder = tempfile::Builder::new();
    let prefix = format!("{}-", mac.replace(':', ""));
    builder.prefix(&prefix).rand_bytes(12);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    // TempDir removes a partial snapshot if validation or local I/O fails.
    let directory = builder.tempdir_in(&parent)?;
    let mut hashes = BTreeMap::new();
    for ((name, data), pin) in fields.iter().zip(&pins) {
        if let Some(data) = data {
            store(&directory.path().join(name), data)?;
            hashes.insert(name, pin);
        }
    }
    let manifest = json!({"mac":mac, "boot_id":boot, "release_sha256":sha256, "files":hashes});
    let mut bytes = serde_json::to_vec_pretty(&manifest)?;
    bytes.push(b'\n');
    store(&directory.path().join("manifest.json"), &bytes)?;
    #[cfg(unix)]
    for path in [directory.path(), parent.as_path()] {
        fs::File::open(path)?.sync_all()?;
    }
    Ok(Backup {
        pins,
        directory: Some(directory.keep()),
        names,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const WIRE: &[u8] =
        b".legacy_firmware_version 1\nvlegacy_firmware_cloud.conf 3\na\0blegacy_firmware_pools.json -\n";

    #[test]
    fn verifies_binary_snapshot_and_skips_missing_files() {
        let root = tempfile::tempdir().unwrap();
        let copy = save(WIRE, root.path(), "01:02:03:04:05:06", "boot", "hash").unwrap();
        assert_eq!(copy.pins, [digest(b"v"), digest(b"a\0b"), "-".into()]);
        let dir = copy.directory.unwrap();
        assert_eq!(fs::read(dir.join(FILES[1])).unwrap(), b"a\0b");
        assert!(!dir.join(FILES[2]).exists());
        let meta: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(meta["files"][FILES[1]], digest(b"a\0b"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(
                dir.join(FILES[1]).metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let empty =
            b".legacy_firmware_version -\nlegacy_firmware_cloud.conf -\nlegacy_firmware_pools.json -\n";
        assert!(save(empty, root.path(), "mac", "boot", "sha")
            .unwrap()
            .directory
            .is_none());
    }

    #[test]
    fn refuses_incomplete_reordered_or_oversized_snapshot() {
        let root = tempfile::tempdir().unwrap();
        for malformed in [
            &WIRE[..WIRE.len() - 1],
            &[WIRE, b"x"].concat(),
            b"legacy_firmware_cloud.conf 1\na",
            b".legacy_firmware_version 1048577\n",
            b".legacy_firmware_version +0\n",
        ] {
            assert!(save(malformed, root.path(), "mac", "boot", "sha").is_err());
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    #[cfg(windows)]
    fn windows_snapshot_inherits_the_backup_parents_private_acl() {
        fn run(script: &str, path: &Path) {
            let output = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .env("UNA_TEST_PATH", path)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let parent = tempfile::tempdir().unwrap();
        run(
            r#"
            $ErrorActionPreference = 'Stop'
            $me = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
            $acl = [System.Security.AccessControl.DirectorySecurity]::new()
            $acl.SetAccessRuleProtection($true, $false)
            $rule = [System.Security.AccessControl.FileSystemAccessRule]::new(
                $me, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow')
            $acl.AddAccessRule($rule)
            Set-Acl -LiteralPath $env:UNA_TEST_PATH -AclObject $acl
        "#,
            parent.path(),
        );

        let dir = save(WIRE, parent.path(), "01:02:03:04:05:06", "boot", "sha")
            .unwrap()
            .directory
            .unwrap();
        assert_eq!(
            dir.parent(),
            Some(fs::canonicalize(parent.path()).unwrap().as_path())
        );
        run(
            r#"
            $ErrorActionPreference = 'Stop'
            $me = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
            $items = @(Get-Item -LiteralPath $env:UNA_TEST_PATH) +
                     @(Get-ChildItem -LiteralPath $env:UNA_TEST_PATH -Force)
            foreach ($item in $items) {
                $acl = Get-Acl -LiteralPath $item.FullName
                $rules = @($acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier]))
                if ($acl.AreAccessRulesProtected -or $rules.Count -eq 0) { throw 'Inheritance lost' }
                foreach ($entry in $rules) {
                    if (-not $entry.IsInherited -or $entry.IdentityReference -ne $me) {
                        throw 'Unexpected access to private backup'
                    }
                }
            }
        "#,
            &parent.path().join(dir.file_name().unwrap()),
        );
    }
}
