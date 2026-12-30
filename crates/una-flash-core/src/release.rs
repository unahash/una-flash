//! Release verification and SD card preparation for Antminer Z15 / Z15e / Z15j and Z11 / Z11e / Z11j controllers.

use crate::catalog::is_lowercase_sha256;
use crate::digest;
use crate::signing::{release_catalog_verifying_key, verify_detached_signature};
use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

const MIB: usize = 1024 * 1024;
const SLOT: usize = 32 * MIB;
const HEADER: usize = 64;
const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_SIG_BYTES: usize = 512;

pub(crate) const BOOT: &str = "30351faf026617cad226bf5583191eeb03712a047546a816b6b93f25884e3861";
pub(crate) const KERNEL: &str = "02cb4168dde354c753d2ebb3ed4a8cd6bc84beac743adec339f9d1c092e9842e";
pub(crate) const DTB: &str = "7df5486a4e88a159c5f22d20a51e36c40d1bbe10a3db8695f0c33fecc4dafbfb";

pub const SD_BOOT_FILES: &[&str] = &[
    "BOOT.bin",
    "devicetree.dtb",
    "uEnv.txt",
    "uramdisk.image.gz",
    "bin/uImage",
    "bin/uramdisk.image.gz",
];

/// Verification policy for local/manual-NAND release archives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReleaseVerifyOptions {
    /// Permit opening an archive without a signed `manifest.json` + `manifest.sig`.
    /// Defaults to `false` (strict Ed25519 verification).
    pub allow_unsigned_local: bool,
}

/// Options controlling SD card extraction safety checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SdPrepareOptions {
    /// Allow writing into a target directory that already contains non-UNA files.
    pub allow_non_empty: bool,
    /// Permit unsigned local test archives without `manifest.json` + `manifest.sig`.
    pub allow_unsigned_local: bool,
}

/// Signed inner manifest (`manifest.json`) bundled inside verified manual-NAND ZIP releases.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseManifest {
    #[serde(default)]
    pub schema_version: Option<u32>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// Map of archive member paths to lowercase 64-hex SHA-256 digests.
    pub files: BTreeMap<String, String>,
}

pub struct Release {
    pub sha256: String,
    pub recovery: String,
    pub image: String,
    pub partition: String,
    pub candidate: Vec<u8>,
}

fn is_valid_runtime_name(name: &str) -> bool {
    // Keep compatibility with existing U-Boot image headers on published Zynq images.
    name.starts_with("UNAos Z15e ")
        || name.starts_with("UNA OS v2 Z15e runtime")
        || name == "UNA OS v2 Z15"
        || name.starts_with("UNA OS v2 Z15 ")
        || name == "UNA OS v2 Z11"
        || name.starts_with("UNA OS v2 Z11 ")
        || name.starts_with("UNA OS v2 Zynq")
        || name == "UNA OS Z15"
        || name.starts_with("UNA OS Z15 ")
        || name == "UNA OS Z11"
        || name.starts_with("UNA OS Z11 ")
        || name.starts_with("UNA OS Zynq")
        || name.starts_with("UNA OS update ")
}

fn is_valid_public_recovery_name(name: &str) -> bool {
    matches!(
        name,
        "UNA OS v2 Zynq recovery"
            | "UNA OS v2 Z15 recovery"
            | "UNA OS v2 Z11 recovery"
            | "UNA OS Zynq recovery"
            | "UNA OS Z15 recovery"
            | "UNA OS Z11 recovery"
    )
}

fn u32_at(slice: &[u8], offset: usize) -> Result<u32> {
    let bytes: [u8; 4] = slice
        .get(offset..offset + 4)
        .context("Truncated U-Boot header field")?
        .try_into()
        .context("Invalid U-Boot header field length")?;
    Ok(u32::from_be_bytes(bytes))
}

fn image_name(data: &[u8]) -> Result<&str> {
    ensure!(data.len() > HEADER, "Incomplete U-Boot image");
    let mut header: [u8; HEADER] = data[..HEADER]
        .try_into()
        .context("Incomplete U-Boot image header")?;
    let crc = u32_at(&header, 4)?;
    header[4..8].fill(0);
    ensure!(
        u32_at(&header, 0)? == 0x27051956
            && u32_at(&header, 12)? as usize == data.len() - HEADER
            && header[29] == 2
            && header[30] == 3
            && crc32fast::hash(&header) == crc
            && crc32fast::hash(&data[HEADER..]) == u32_at(&header, 24)?,
        "Invalid ARM U-Boot ramdisk or CRC"
    );
    Ok(std::str::from_utf8(&data[32..64])?.trim_end_matches('\0'))
}

fn partition_hash(image: &[u8]) -> Result<String> {
    let mut remaining = SLOT
        .checked_sub(image.len())
        .context("Image exceeds 32 MiB NAND partition slot")?;
    let fill = [0xff; 8192];
    let mut hash = Sha256::new();
    hash.update(image);
    while remaining > 0 {
        let n = remaining.min(fill.len());
        hash.update(&fill[..n]);
        remaining -= n;
    }
    Ok(hex::encode(hash.finalize()))
}

fn member(archive: &mut ZipArchive<Cursor<Vec<u8>>>, name: &str, limit: usize) -> Result<Vec<u8>> {
    let entry = archive
        .by_name(name)
        .with_context(|| format!("Release is missing {name}"))?;
    let size = entry.size();
    ensure!(
        size > 0 && size <= limit as u64 && entry.is_file(),
        "Invalid size or type of {name}"
    );
    let mut out = Vec::with_capacity(size as usize);
    entry.take(size + 1).read_to_end(&mut out)?;
    ensure!(
        out.len() as u64 == size,
        "Incomplete or excessive data in {name}"
    );
    Ok(out)
}

fn open_verified_zip(path: &Path, expected: &str) -> Result<(String, ZipArchive<Cursor<Vec<u8>>>)> {
    ensure!(
        expected.len() == 64 && expected.bytes().all(|c| c.is_ascii_hexdigit()),
        "Expected a trusted release SHA-256 (64 hex digits)"
    );
    let file = File::open(path).context("Cannot open firmware file")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= (96 * MIB) as u64,
        "Expected a manual Z15 NAND release ZIP under 96 MiB"
    );
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.take((96 * MIB + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= 96 * MIB, "Excessive ZIP size");
    let sha256 = digest(&data);
    ensure!(
        sha256.eq_ignore_ascii_case(expected),
        "Release SHA-256 mismatch"
    );
    let z = ZipArchive::new(Cursor::new(data))?;
    ensure!(
        z.len() <= 64 && !z.metadata().has_duplicate_names(),
        "Duplicate or excessive ZIP entries"
    );
    Ok((sha256, z))
}

fn validate_archive_entry_names(z: &ZipArchive<Cursor<Vec<u8>>>) -> Result<()> {
    for raw_name in z.file_names_raw() {
        let name = std::str::from_utf8(raw_name)
            .context("Release archive contains a non-UTF-8 entry name")?;
        ensure!(
            !name.starts_with('/')
                && !name.starts_with('\\')
                && !name.contains("..")
                && !(name.as_bytes().get(1) == Some(&b':')
                    && name.as_bytes()[0].is_ascii_alphabetic())
                && !name.starts_with("UNA-NAND-BACKUP/")
                && name != "UNA-NAND-BACKUP"
                && !name.starts_with("una/"),
            "Release archive contains disallowed or controller-bound entry: {name}"
        );
    }
    Ok(())
}

fn has_clean_installer_env(env: &[u8]) -> bool {
    env.split(|&b| b == b'\n')
        .next()
        .unwrap_or_default()
        .split(u8::is_ascii_whitespace)
        .any(|s| s == b"una_clean_installer=1")
}

/// Verify optional/required `manifest.json` + `manifest.sig` Ed25519 signature and member SHA-256 digests.
fn verify_archive_manifest(
    z: &mut ZipArchive<Cursor<Vec<u8>>>,
    verifying_key: &VerifyingKey,
    options: ReleaseVerifyOptions,
    expected_model: Option<&str>,
    verified_digests: &BTreeMap<&str, String>,
) -> Result<()> {
    let has_manifest = z.file_names_raw().any(|n| n == b"manifest.json");
    let has_sig = z.file_names_raw().any(|n| n == b"manifest.sig");

    if !has_manifest && !has_sig {
        ensure!(
            options.allow_unsigned_local,
            "Release archive is missing signed manifest (manifest.json and manifest.sig). Refusing unsigned image; pass --allow-unsigned-local only for custom local test images."
        );
        return Ok(());
    }

    ensure!(
        has_manifest && has_sig,
        "Incomplete signed manifest in archive: both manifest.json and manifest.sig are required"
    );

    let manifest_bytes = member(z, "manifest.json", MAX_MANIFEST_BYTES)?;
    let sig_bytes = member(z, "manifest.sig", MAX_SIG_BYTES)?;
    verify_detached_signature(&manifest_bytes, &sig_bytes, verifying_key)
        .context("Release archive manifest.sig failed Ed25519 verification")?;

    let manifest: ReleaseManifest =
        serde_json::from_slice(&manifest_bytes).context("Failed parsing manifest.json")?;
    ensure!(
        !manifest.files.is_empty(),
        "Signed manifest.json contains no file digests"
    );

    if let Some(manifest_model) = manifest.model.as_deref() {
        if let Some(want_model) = expected_model {
            let family_ok = match want_model {
                "z15" | "z15e" | "z15j" => {
                    manifest_model.eq_ignore_ascii_case("z15-family")
                        || manifest_model.eq_ignore_ascii_case("z15")
                }
                "z11" | "z11e" | "z11j" => {
                    manifest_model.eq_ignore_ascii_case("z11-family")
                        || manifest_model.eq_ignore_ascii_case("z11")
                }
                _ => false,
            };
            ensure!(
                manifest_model.eq_ignore_ascii_case(want_model) || family_ok,
                "Signed manifest model '{manifest_model}' does not match requested model '{want_model}'"
            );
        } else {
            ensure!(
                matches!(
                    manifest_model.to_ascii_lowercase().as_str(),
                    "z15" | "z15e" | "z15j" | "z15-family" | "z11" | "z11e" | "z11j" | "z11-family"
                ),
                "Unsupported signed manifest model '{manifest_model}'"
            );
        }
    }

    // Require every verified boot/rootfs member (including both ramdisks) to be pinned in manifest.files.
    for (member_name, actual_sha) in verified_digests {
        let expected_sha = manifest.files.get(*member_name).with_context(|| {
            format!("Signed manifest.json is missing SHA-256 entry for {member_name}")
        })?;
        ensure!(
            is_lowercase_sha256(expected_sha),
            "Invalid SHA-256 in manifest.json for {member_name}"
        );
        ensure!(
            actual_sha == expected_sha,
            "Signed SHA-256 mismatch for {member_name}: archive has {actual_sha}, manifest requires {expected_sha}"
        );
    }

    // Verify any additional files listed in manifest.json.
    for (path, expected_sha) in &manifest.files {
        ensure!(
            is_lowercase_sha256(expected_sha),
            "Invalid SHA-256 in manifest.json for {path}"
        );
        if verified_digests.contains_key(path.as_str()) {
            continue;
        }
        let data = member(z, path, 40 * MIB)?;
        let actual_sha = digest(&data);
        ensure!(
            &actual_sha == expected_sha,
            "Signed SHA-256 mismatch for {path}: archive has {actual_sha}, manifest requires {expected_sha}"
        );
    }

    Ok(())
}

/// Offline verification of a public clean UNA OS `manual-nand` ZIP release (strict Ed25519 manifest check).
pub fn verify_public_release(path: &Path, expected_sha256: &str, model: &str) -> Result<()> {
    verify_public_release_with_options(
        path,
        expected_sha256,
        model,
        ReleaseVerifyOptions::default(),
    )
}

/// Offline verification of a public clean UNA OS `manual-nand` ZIP release with explicit policy.
pub fn verify_public_release_with_options(
    path: &Path,
    expected_sha256: &str,
    model: &str,
    options: ReleaseVerifyOptions,
) -> Result<()> {
    let key = release_catalog_verifying_key()?;
    verify_public_release_with_hashes_and_key(
        path,
        expected_sha256,
        model,
        KERNEL,
        DTB,
        &key,
        options,
    )
}

pub(crate) fn verify_public_release_with_hashes_and_key(
    path: &Path,
    expected_sha256: &str,
    model: &str,
    kernel_sha256: &str,
    dtb_sha256: &str,
    verifying_key: &VerifyingKey,
    options: ReleaseVerifyOptions,
) -> Result<()> {
    verify_public_release_inner(
        path,
        expected_sha256,
        Some(model),
        kernel_sha256,
        dtb_sha256,
        verifying_key,
        options,
    )
}

fn verify_public_release_inner(
    path: &Path,
    expected_sha256: &str,
    expected_model: Option<&str>,
    kernel_sha256: &str,
    dtb_sha256: &str,
    verifying_key: &VerifyingKey,
    options: ReleaseVerifyOptions,
) -> Result<()> {
    if let Some(model) = expected_model {
        ensure!(
            matches!(model, "z15" | "z15e" | "z15j" | "z11" | "z11e" | "z11j"),
            "Unsupported public manual-NAND model: {model}"
        );
    }
    let (_, mut z) = open_verified_zip(path, expected_sha256)?;
    validate_archive_entry_names(&z)?;

    let candidate = member(&mut z, "bin/uramdisk.image.gz", SLOT)?;
    ensure!(
        is_valid_runtime_name(image_name(&candidate)?),
        "Expected a UNA OS Zynq runtime"
    );
    let uimage = member(&mut z, "bin/uImage", 8 * MIB)?;
    let dtb = member(&mut z, "devicetree.dtb", MIB)?;
    let uimage_sha = digest(&uimage);
    let dtb_sha = digest(&dtb);
    ensure!(
        uimage_sha == kernel_sha256 && dtb_sha == dtb_sha256,
        "Unsupported Zynq family kernel or device tree"
    );
    let env = member(&mut z, "uEnv.txt", 4096)?;
    ensure!(
        has_clean_installer_env(&env),
        "Expected a manual NAND recovery release"
    );
    let recovery_image = member(&mut z, "uramdisk.image.gz", SLOT)?;
    let recovery_name = image_name(&recovery_image)?;
    ensure!(
        is_valid_public_recovery_name(recovery_name),
        "Unqualified public recovery profile: {recovery_name}"
    );

    let mut verified_digests = BTreeMap::new();
    verified_digests.insert("bin/uramdisk.image.gz", digest(&candidate));
    verified_digests.insert("uramdisk.image.gz", digest(&recovery_image));
    verified_digests.insert("bin/uImage", uimage_sha);
    verified_digests.insert("devicetree.dtb", dtb_sha);
    verified_digests.insert("uEnv.txt", digest(&env));

    if z.file_names_raw().any(|n| n == b"BOOT.bin") {
        let boot = member(&mut z, "BOOT.bin", 40 * MIB)?;
        let boot_sha = digest(&boot);
        let valid_boot = boot_sha == BOOT
            || (boot.len() >= 0x28 && &boot[0x20..0x28] == b"\x66\x55\x99\xaaXNLX");
        ensure!(valid_boot, "Invalid BOOT.bin image");
        verified_digests.insert("BOOT.bin", boot_sha);
    }

    verify_archive_manifest(
        &mut z,
        verifying_key,
        options,
        expected_model,
        &verified_digests,
    )?;
    Ok(())
}

fn is_forbidden_sd_target(canonical: &Path) -> bool {
    if canonical.parent().is_none() {
        return true;
    }

    for env_var in ["HOME", "USERPROFILE"] {
        if let Some(home) = std::env::var_os(env_var).filter(|v| !v.is_empty()) {
            let home_path = PathBuf::from(home);
            let home_canon = std::fs::canonicalize(&home_path).unwrap_or(home_path);
            if canonical == home_canon {
                return true;
            }
        }
    }

    #[cfg(unix)]
    {
        const UNIX_SYSTEM_DIRS: &[&str] = &[
            "/bin",
            "/sbin",
            "/usr",
            "/etc",
            "/var",
            "/lib",
            "/lib64",
            "/boot",
            "/dev",
            "/proc",
            "/sys",
            "/root",
            "/opt",
            "/System",
            "/Library",
            "/Applications",
            "/Users",
            "/home",
        ];
        for sys in UNIX_SYSTEM_DIRS {
            let sys_path = Path::new(sys);
            if canonical == sys_path {
                return true;
            }
            if matches!(
                *sys,
                "/bin"
                    | "/sbin"
                    | "/usr"
                    | "/etc"
                    | "/lib"
                    | "/lib64"
                    | "/boot"
                    | "/dev"
                    | "/proc"
                    | "/sys"
                    | "/System"
            ) && canonical.starts_with(sys_path)
            {
                return true;
            }
        }
    }

    #[cfg(windows)]
    {
        let lower = canonical
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_ascii_lowercase();
        let trimmed = lower.trim_end_matches('\\');
        if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
            // Do not allow writing directly to the system drive root (e.g. C:\).
            let sys_drive = std::env::var("SystemDrive")
                .unwrap_or_else(|_| "C:".to_owned())
                .to_ascii_lowercase();
            if trimmed == sys_drive {
                return true;
            }
        }
        for forbidden in [
            r"c:\windows",
            r"c:\program files",
            r"c:\program files (x86)",
            r"c:\programdata",
            r"c:\users",
        ] {
            if trimmed == forbidden || trimmed.starts_with(&format!(r"{forbidden}\")) {
                return true;
            }
        }
    }

    false
}

fn resolve_sd_target_path(dest: &Path) -> Result<PathBuf> {
    if dest.exists() || std::fs::symlink_metadata(dest).is_ok() {
        let meta = std::fs::symlink_metadata(dest)
            .with_context(|| format!("Cannot inspect SD target {}", dest.display()))?;
        ensure!(
            !meta.file_type().is_symlink(),
            "Refusing to write SD files into a symbolic link: {}",
            dest.display()
        );
        ensure!(
            meta.is_dir(),
            "SD target path is not a directory: {}",
            dest.display()
        );
        return std::fs::canonicalize(dest)
            .with_context(|| format!("Cannot resolve SD target {}", dest.display()));
    }

    let mut pending = Vec::new();
    let mut ancestor = dest;
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            bail!("Invalid SD target path: {}", dest.display());
        };
        pending.push(name.to_os_string());
        ancestor = ancestor
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
    }
    let meta = std::fs::symlink_metadata(ancestor)
        .with_context(|| format!("Cannot inspect parent directory {}", ancestor.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_dir(),
        "SD target parent is not a real directory: {}",
        ancestor.display()
    );
    let mut resolved = std::fs::canonicalize(ancestor)?;
    for part in pending.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn is_benign_sd_entry(name: &str) -> bool {
    matches!(
        name,
        "BOOT.bin"
            | "devicetree.dtb"
            | "uEnv.txt"
            | "uramdisk.image.gz"
            | "bin"
            | "UNA-NAND-STATUS.txt"
            | "UNA-NAND-BACKUP"
            | "System Volume Information"
            | ".Spotlight-V100"
            | ".fseventsd"
            | ".Trashes"
            | "._.Trashes"
            | "LOST.DIR"
    )
}

fn validate_sd_directory_contents(dest: &Path, allow_non_empty: bool) -> Result<()> {
    if !dest.exists() {
        return Ok(());
    }
    let bin_dir = dest.join("bin");
    if let Ok(meta) = std::fs::symlink_metadata(&bin_dir) {
        ensure!(
            !meta.file_type().is_symlink() && meta.is_dir(),
            "Refusing to write into non-directory or symbolic link {}",
            bin_dir.display()
        );
        if !allow_non_empty {
            for entry in std::fs::read_dir(&bin_dir)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                ensure!(
                    matches!(name.as_str(), "uImage" | "uramdisk.image.gz"),
                    "Refusing to overwrite non-empty target directory: unexpected entry bin/{name}. Pass --allow-non-empty to confirm."
                );
            }
        }
    }

    if !allow_non_empty {
        for entry in std::fs::read_dir(dest)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            ensure!(
                is_benign_sd_entry(&name),
                "Refusing to write into non-empty directory containing '{name}'. Select a dedicated FAT32 SD card or pass --allow-non-empty to confirm."
            );
        }
    }

    Ok(())
}

fn remove_stale_sd_file(path: &Path) -> Result<()> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(());
    };
    ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "Refusing to modify symbolic link or non-file {}",
        path.display()
    );
    std::fs::remove_file(path)
        .with_context(|| format!("Failed removing stale SD file {}", path.display()))
}

/// Safely verify a public clean UNA OS `manual-nand` ZIP and extract its boot files into `dest`.
pub fn prepare_sd_dir(firmware: &Path, expected_sha256: &str, dest: &Path) -> Result<Vec<String>> {
    prepare_sd_dir_with_options(firmware, expected_sha256, dest, SdPrepareOptions::default())
}

/// Safely verify a public clean UNA OS `manual-nand` ZIP and extract its boot files into `dest`
/// using explicit safety and verification options.
pub fn prepare_sd_dir_with_options(
    firmware: &Path,
    expected_sha256: &str,
    dest: &Path,
    options: SdPrepareOptions,
) -> Result<Vec<String>> {
    let key = release_catalog_verifying_key()?;
    prepare_sd_dir_with_hashes_and_key(firmware, expected_sha256, dest, KERNEL, DTB, &key, options)
}

fn prepare_sd_dir_with_hashes_and_key(
    firmware: &Path,
    expected_sha256: &str,
    dest: &Path,
    kernel_sha256: &str,
    dtb_sha256: &str,
    verifying_key: &VerifyingKey,
    options: SdPrepareOptions,
) -> Result<Vec<String>> {
    let resolved_dest = resolve_sd_target_path(dest)?;
    ensure!(
        !is_forbidden_sd_target(&resolved_dest),
        "Refusing to write SD boot files to home, root, or system directory: {}",
        resolved_dest.display()
    );
    validate_sd_directory_contents(dest, options.allow_non_empty)?;

    verify_public_release_inner(
        firmware,
        expected_sha256,
        None,
        kernel_sha256,
        dtb_sha256,
        verifying_key,
        ReleaseVerifyOptions {
            allow_unsigned_local: options.allow_unsigned_local,
        },
    )?;
    let (_, mut z) = open_verified_zip(firmware, expected_sha256)?;

    let file_specs: &[(&str, usize, bool)] = &[
        ("BOOT.bin", 40 * MIB, false),
        ("devicetree.dtb", MIB, true),
        ("uEnv.txt", 4096, true),
        ("uramdisk.image.gz", SLOT, true),
        ("bin/uImage", 8 * MIB, true),
        ("bin/uramdisk.image.gz", SLOT, true),
    ];

    std::fs::create_dir_all(dest)
        .with_context(|| format!("Failed creating SD target directory {}", dest.display()))?;
    // Re-check dest after creation to avoid TOCTOU symlink swaps.
    let dest_meta = std::fs::symlink_metadata(dest)?;
    ensure!(
        !dest_meta.file_type().is_symlink() && dest_meta.is_dir(),
        "SD target directory became a symbolic link: {}",
        dest.display()
    );

    // Clear stale recovery status so the controller installer will not abort on a previous run.
    remove_stale_sd_file(&dest.join("UNA-NAND-STATUS.txt"))?;
    let has_boot_bin = z.file_names_raw().any(|n| n == b"BOOT.bin");
    if !has_boot_bin {
        remove_stale_sd_file(&dest.join("BOOT.bin"))?;
    }

    let mut extracted = Vec::new();
    for &(rel_path, limit, required) in file_specs {
        let present = z.file_names_raw().any(|n| n == rel_path.as_bytes());
        if !present {
            ensure!(!required, "Release is missing required SD file {rel_path}");
            continue;
        }
        let path_obj = Path::new(rel_path);
        ensure!(
            path_obj
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
            "Unsafe SD extraction path: {rel_path}"
        );
        let bytes = member(&mut z, rel_path, limit)?;
        let target_path = dest.join(path_obj);
        let parent = target_path.parent().context("Missing target parent dir")?;
        if parent != dest {
            if let Ok(meta) = std::fs::symlink_metadata(parent) {
                ensure!(
                    !meta.file_type().is_symlink() && meta.is_dir(),
                    "Refusing to traverse symbolic link or non-directory {}",
                    parent.display()
                );
            } else {
                std::fs::create_dir(parent)
                    .with_context(|| format!("Failed creating {}", parent.display()))?;
            }
            let parent_meta = std::fs::symlink_metadata(parent)?;
            ensure!(
                !parent_meta.file_type().is_symlink() && parent_meta.is_dir(),
                "Target parent became a symbolic link: {}",
                parent.display()
            );
        }
        if let Ok(existing_meta) = std::fs::symlink_metadata(&target_path) {
            ensure!(
                !existing_meta.file_type().is_symlink() && existing_meta.is_file(),
                "Refusing to overwrite symbolic link or non-file {}",
                target_path.display()
            );
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.as_file_mut().write_all(&bytes)?;
        temp.as_file_mut().sync_all()?;
        temp.persist(&target_path)
            .map_err(|e| e.error)
            .with_context(|| format!("Failed writing {}", target_path.display()))?;
        extracted.push(rel_path.to_owned());
    }
    Ok(extracted)
}

impl Release {
    pub fn open(path: &Path, expected: &str) -> Result<Self> {
        Self::open_with_options(path, expected, ReleaseVerifyOptions::default())
    }

    pub fn open_with_options(
        path: &Path,
        expected: &str,
        options: ReleaseVerifyOptions,
    ) -> Result<Self> {
        let key = release_catalog_verifying_key()?;
        Self::open_with_hashes_and_key(path, expected, KERNEL, DTB, &key, options)
    }

    fn open_with_hashes_and_key(
        path: &Path,
        expected: &str,
        kernel_sha256: &str,
        dtb_sha256: &str,
        verifying_key: &VerifyingKey,
        options: ReleaseVerifyOptions,
    ) -> Result<Self> {
        let (sha256, mut z) = open_verified_zip(path, expected)?;
        validate_archive_entry_names(&z)?;

        let candidate = member(&mut z, "bin/uramdisk.image.gz", SLOT)?;
        ensure!(
            is_valid_runtime_name(image_name(&candidate)?),
            "Expected a UNA OS Zynq runtime"
        );
        let uimage = member(&mut z, "bin/uImage", 8 * MIB)?;
        let dtb = member(&mut z, "devicetree.dtb", MIB)?;
        let uimage_sha = digest(&uimage);
        let dtb_sha = digest(&dtb);
        ensure!(
            uimage_sha == kernel_sha256 && dtb_sha == dtb_sha256,
            "Unsupported Zynq family kernel or device tree"
        );
        let env = member(&mut z, "uEnv.txt", 4096)?;
        ensure!(
            has_clean_installer_env(&env),
            "Expected a manual NAND recovery release"
        );
        let recovery_image = member(&mut z, "uramdisk.image.gz", SLOT)?;
        let recovery_name = image_name(&recovery_image)?;
        ensure!(
            is_valid_public_recovery_name(recovery_name),
            "Unqualified public recovery profile: {recovery_name}"
        );
        let recovery = digest(&recovery_image);
        drop(recovery_image);
        let partition = partition_hash(&candidate)?;
        let image = digest(&candidate);

        let mut verified_digests = BTreeMap::new();
        verified_digests.insert("bin/uramdisk.image.gz", image.clone());
        verified_digests.insert("uramdisk.image.gz", recovery.clone());
        verified_digests.insert("bin/uImage", uimage_sha);
        verified_digests.insert("devicetree.dtb", dtb_sha);
        verified_digests.insert("uEnv.txt", digest(&env));

        if z.file_names_raw().any(|n| n == b"BOOT.bin") {
            let boot = member(&mut z, "BOOT.bin", 40 * MIB)?;
            let boot_sha = digest(&boot);
            let valid_boot = boot_sha == BOOT
                || (boot.len() >= 0x28 && &boot[0x20..0x28] == b"\x66\x55\x99\xaaXNLX");
            ensure!(valid_boot, "Invalid BOOT.bin image");
            verified_digests.insert("BOOT.bin", boot_sha);
        }

        verify_archive_manifest(&mut z, verifying_key, options, None, &verified_digests)?;

        Ok(Self {
            sha256,
            recovery,
            image,
            partition,
            candidate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use zip::write::SimpleFileOptions;

    fn test_signing_key() -> SigningKey {
        SigningKey::from_bytes(&[42u8; 32])
    }

    fn named_image(image_label: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 64];
        bytes[..4].copy_from_slice(&0x27051956u32.to_be_bytes());
        bytes[12..16].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        bytes[24..28].copy_from_slice(&crc32fast::hash(payload).to_be_bytes());
        bytes[29] = 2;
        bytes[30] = 3;
        bytes[32..32 + image_label.len()].copy_from_slice(image_label);
        let crc = crc32fast::hash(&bytes);
        bytes[4..8].copy_from_slice(&crc.to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn image(payload: &[u8]) -> Vec<u8> {
        named_image(b"UNA OS Z15 runtime", payload)
    }

    fn write_public_zip(
        path: &Path,
        runtime_name: &[u8],
        recovery_name: &[u8],
        extra: &[(&str, &[u8])],
        sign_with: Option<&SigningKey>,
    ) -> (String, String, String) {
        write_public_zip_with_model(
            path,
            runtime_name,
            recovery_name,
            extra,
            sign_with,
            Some("z15-family"),
        )
    }

    fn write_public_zip_with_model(
        path: &Path,
        runtime_name: &[u8],
        recovery_name: &[u8],
        extra: &[(&str, &[u8])],
        sign_with: Option<&SigningKey>,
        manifest_model: Option<&str>,
    ) -> (String, String, String) {
        let kernel = b"fixture-kernel";
        let dtb = b"fixture-dtb";
        let runtime_img = named_image(runtime_name, b"runtime");
        let recovery_img = named_image(recovery_name, b"recovery");
        let uenv = b"bootargs=console=ttyPS0 una_clean_installer=1\n";

        let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
        let opts = SimpleFileOptions::default();
        let mut manifest_files = BTreeMap::new();

        for (name, content) in [
            ("bin/uramdisk.image.gz", runtime_img.as_slice()),
            ("bin/uImage", kernel.as_slice()),
            ("devicetree.dtb", dtb.as_slice()),
            ("uEnv.txt", uenv.as_slice()),
            ("uramdisk.image.gz", recovery_img.as_slice()),
        ] {
            writer.start_file(name, opts).unwrap();
            writer.write_all(content).unwrap();
            manifest_files.insert(name.to_owned(), digest(content));
        }
        for &(name, content) in extra {
            writer.start_file(name, opts).unwrap();
            writer.write_all(content).unwrap();
            if name == "BOOT.bin" {
                manifest_files.insert(name.to_owned(), digest(content));
            }
        }
        if let Some(key) = sign_with {
            let manifest = ReleaseManifest {
                schema_version: Some(1),
                version: Some("2.0.0".into()),
                model: manifest_model.map(str::to_owned),
                files: manifest_files,
            };
            let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
            let sig = key.sign(&manifest_bytes).to_bytes();
            writer.start_file("manifest.json", opts).unwrap();
            writer.write_all(&manifest_bytes).unwrap();
            writer.start_file("manifest.sig", opts).unwrap();
            writer.write_all(&sig).unwrap();
        }
        writer.finish().unwrap();
        let zip_sha = digest(&std::fs::read(path).unwrap());
        (zip_sha, digest(kernel), digest(dtb))
    }

    #[test]
    fn accepts_una_os_runtime_names() {
        for valid in [
            "UNAos Z15e runtime",
            "UNA OS v2 Z15e runtime",
            "UNA OS v2 Z15e runtime r80",
            "UNA OS v2 Z15",
            "UNA OS v2 Z15 runtime",
            "UNA OS v2 Z11",
            "UNA OS v2 Z11 runtime",
            "UNA OS v2 Zynq",
            "UNA OS v2 Zynq runtime",
            "UNA OS Z15",
            "UNA OS Z15 runtime",
            "UNA OS Z11",
            "UNA OS Z11 runtime",
            "UNA OS Zynq runtime",
            "UNA OS update 2.0.0",
        ] {
            assert!(is_valid_runtime_name(valid), "should accept {valid}");
        }
        for invalid in [
            "Stock Z15e firmware",
            "UNAos Z15e",
            "UNA OS v2 Z15k runtime",
            "",
        ] {
            assert!(!is_valid_runtime_name(invalid), "should reject {invalid}");
        }
    }

    #[test]
    fn public_release_verification_requires_ed25519_manifest_by_default() {
        let key = test_signing_key();
        let vk = key.verifying_key();
        let temp = tempfile::tempdir().unwrap();
        let mut boot = vec![0u8; 0x30];
        boot[0x20..0x28].copy_from_slice(b"\x66\x55\x99\xaaXNLX");

        // Signed archive passes strict verification for all Z15 family models.
        let path = temp.path().join("signed-public.zip");
        let (sha, k_sha, d_sha) = write_public_zip(
            &path,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Zynq recovery",
            &[("BOOT.bin", &boot)],
            Some(&key),
        );
        for model in ["z15", "z15e", "z15j"] {
            verify_public_release_with_hashes_and_key(
                &path,
                &sha,
                model,
                &k_sha,
                &d_sha,
                &vk,
                ReleaseVerifyOptions::default(),
            )
            .unwrap();
        }

        // Wrong verifying key fails closed.
        let other_vk = SigningKey::from_bytes(&[99u8; 32]).verifying_key();
        assert!(verify_public_release_with_hashes_and_key(
            &path,
            &sha,
            "z15e",
            &k_sha,
            &d_sha,
            &other_vk,
            ReleaseVerifyOptions::default(),
        )
        .is_err());

        // Unsigned archive fails closed by default, succeeds only with allow_unsigned_local.
        let unsigned_path = temp.path().join("unsigned-local.zip");
        let (u_sha, uk, ud) = write_public_zip(
            &unsigned_path,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Zynq recovery",
            &[("BOOT.bin", &boot)],
            None,
        );
        let err = verify_public_release_with_hashes_and_key(
            &unsigned_path,
            &u_sha,
            "z15e",
            &uk,
            &ud,
            &vk,
            ReleaseVerifyOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("missing signed manifest"));

        verify_public_release_with_hashes_and_key(
            &unsigned_path,
            &u_sha,
            "z15e",
            &uk,
            &ud,
            &vk,
            ReleaseVerifyOptions {
                allow_unsigned_local: true,
            },
        )
        .unwrap();

        let err = verify_public_release(&path, &sha, "s19").unwrap_err();
        assert!(err
            .to_string()
            .contains("Unsupported public manual-NAND model"));

        let err = verify_public_release(&path, &"0".repeat(64), "z15e").unwrap_err();
        assert_eq!(err.to_string(), "Release SHA-256 mismatch");

        let backup_path = temp.path().join("with-backup.zip");
        let (backup_sha, _, _) = write_public_zip(
            &backup_path,
            b"UNA OS v2 Zynq",
            b"UNA OS v2 Z15 recovery",
            &[("UNA-NAND-BACKUP/ramfs.bin", b"secret")],
            Some(&key),
        );
        let err = verify_public_release(&backup_path, &backup_sha, "z15e").unwrap_err();
        assert!(err.to_string().contains("UNA-NAND-BACKUP/ramfs.bin"));
    }

    #[test]
    fn signed_manifest_rejects_tampered_ramdisk_even_with_valid_uboot_crc() {
        let key = test_signing_key();
        let vk = key.verifying_key();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tampered-ramdisk.zip");
        let kernel = b"fixture-kernel";
        let dtb = b"fixture-dtb";
        let uenv = b"bootargs=console=ttyPS0 una_clean_installer=1\n";
        let orig_runtime = named_image(b"UNA OS v2 Z15", b"authentic-runtime");
        let tampered_runtime = named_image(b"UNA OS v2 Z15", b"evil-runtime-valid-crc");
        let recovery_img = named_image(b"UNA OS v2 Zynq recovery", b"recovery");

        let mut files = BTreeMap::new();
        files.insert("bin/uramdisk.image.gz".into(), digest(&orig_runtime));
        files.insert("uramdisk.image.gz".into(), digest(&recovery_img));
        files.insert("bin/uImage".into(), digest(kernel));
        files.insert("devicetree.dtb".into(), digest(dtb));
        files.insert("uEnv.txt".into(), digest(uenv));
        let manifest_bytes = serde_json::to_vec(&ReleaseManifest {
            schema_version: Some(1),
            version: Some("2.0.0".into()),
            model: Some("z15".into()),
            files,
        })
        .unwrap();
        let sig = key.sign(&manifest_bytes).to_bytes();

        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        let opts = SimpleFileOptions::default();
        for (name, content) in [
            ("bin/uramdisk.image.gz", tampered_runtime.as_slice()),
            ("bin/uImage", kernel.as_slice()),
            ("devicetree.dtb", dtb.as_slice()),
            ("uEnv.txt", uenv.as_slice()),
            ("uramdisk.image.gz", recovery_img.as_slice()),
            ("manifest.json", manifest_bytes.as_slice()),
            ("manifest.sig", sig.as_slice()),
        ] {
            writer.start_file(name, opts).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap();
        let sha = digest(&std::fs::read(&path).unwrap());

        let err = Release::open_with_hashes_and_key(
            &path,
            &sha,
            &digest(kernel),
            &digest(dtb),
            &vk,
            ReleaseVerifyOptions::default(),
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("Signed SHA-256 mismatch"));
    }

    #[test]
    fn header_and_payload_crc() {
        let good = image(b"payload");
        assert_eq!(image_name(&good).unwrap(), "UNA OS Z15 runtime");
        for offset in [0, 4, 12, 24, 29, 30, 40, 65] {
            let mut bad = good.clone();
            bad[offset] ^= 1;
            assert!(image_name(&bad).is_err());
        }
        assert!(image_name(&good[..63]).is_err());
    }

    #[test]
    fn partition_hash_rejects_oversized_image() {
        let oversized = vec![0u8; SLOT + 1];
        assert!(partition_hash(&oversized).is_err());
    }

    #[test]
    fn verify_before_using_archive_contents() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("release.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        writer
            .start_file("bin/uramdisk.image.gz", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"broken").unwrap();
        writer.finish().unwrap();
        let error = Release::open(&path, &"0".repeat(64)).err().unwrap();
        assert_eq!(error.to_string(), "Release SHA-256 mismatch");
        let error = Release::open(&path, &digest(&std::fs::read(path.clone()).unwrap()))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "Incomplete U-Boot image");
    }

    #[test]
    fn public_release_opens_cleanly_and_rejects_bad_entries() {
        let key = test_signing_key();
        let vk = key.verifying_key();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("public.zip");
        let mut boot = vec![0u8; 0x30];
        boot[0x20..0x28].copy_from_slice(b"\x66\x55\x99\xaaXNLX");
        let (sha, k_sha, d_sha) = write_public_zip(
            &path,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Z15 recovery",
            &[("BOOT.bin", &boot)],
            Some(&key),
        );
        let rel = Release::open_with_hashes_and_key(
            &path,
            &sha,
            &k_sha,
            &d_sha,
            &vk,
            ReleaseVerifyOptions::default(),
        )
        .unwrap();
        assert_eq!(rel.sha256, sha);

        let bad_path = temp.path().join("public-with-backup.zip");
        let (bad_sha, bk, bd) = write_public_zip(
            &bad_path,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Z15 recovery",
            &[("UNA-NAND-BACKUP/ramfs.bin", b"secret")],
            Some(&key),
        );
        assert!(Release::open_with_hashes_and_key(
            &bad_path,
            &bad_sha,
            &bk,
            &bd,
            &vk,
            ReleaseVerifyOptions::default(),
        )
        .is_err());

        let trav_path = temp.path().join("public-with-traversal.zip");
        let (trav_sha, tk, td) = write_public_zip(
            &trav_path,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Z15 recovery",
            &[("../escape.txt", b"boom")],
            Some(&key),
        );
        assert!(Release::open_with_hashes_and_key(
            &trav_path,
            &trav_sha,
            &tk,
            &td,
            &vk,
            ReleaseVerifyOptions::default(),
        )
        .is_err());
    }

    #[test]
    fn prepare_sd_dir_hardens_symlinks_non_empty_and_stale_files() {
        let key = test_signing_key();
        let vk = key.verifying_key();
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("public.zip");
        let mut boot = vec![0u8; 0x30];
        boot[0x20..0x28].copy_from_slice(b"\x66\x55\x99\xaaXNLX");
        let (sha, k_sha, d_sha) = write_public_zip(
            &zip_path,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Z15 recovery",
            &[("BOOT.bin", &boot), ("EXTRA.txt", b"ignore-me")],
            Some(&key),
        );

        let sd = temp.path().join("sd");
        std::fs::create_dir(&sd).unwrap();
        // Pre-populate stale UNA-NAND-STATUS.txt — must be removed automatically.
        std::fs::write(sd.join("UNA-NAND-STATUS.txt"), b"old-status").unwrap();

        let extracted = prepare_sd_dir_with_hashes_and_key(
            &zip_path,
            &sha,
            &sd,
            &k_sha,
            &d_sha,
            &vk,
            SdPrepareOptions::default(),
        )
        .unwrap();
        assert_eq!(extracted.len(), 6);
        for file in SD_BOOT_FILES {
            assert!(sd.join(file).is_file(), "missing extracted {file}");
        }
        assert!(!sd.join("EXTRA.txt").exists());
        assert!(!sd.join("UNA-NAND-STATUS.txt").exists());

        // Writing a release without BOOT.bin must remove stale BOOT.bin.
        let no_boot_zip = temp.path().join("no-boot.zip");
        let (nb_sha, nb_k, nb_d) = write_public_zip(
            &no_boot_zip,
            b"UNA OS v2 Z15",
            b"UNA OS v2 Z15 recovery",
            &[],
            Some(&key),
        );
        prepare_sd_dir_with_hashes_and_key(
            &no_boot_zip,
            &nb_sha,
            &sd,
            &nb_k,
            &nb_d,
            &vk,
            SdPrepareOptions::default(),
        )
        .unwrap();
        assert!(!sd.join("BOOT.bin").exists());

        // Non-empty directory with foreign file must be rejected unless allow_non_empty is set.
        let foreign_dir = temp.path().join("foreign");
        std::fs::create_dir(&foreign_dir).unwrap();
        std::fs::write(foreign_dir.join("personal.txt"), b"keep-safe").unwrap();
        assert!(prepare_sd_dir_with_hashes_and_key(
            &zip_path,
            &sha,
            &foreign_dir,
            &k_sha,
            &d_sha,
            &vk,
            SdPrepareOptions::default(),
        )
        .is_err());
        assert!(prepare_sd_dir_with_hashes_and_key(
            &zip_path,
            &sha,
            &foreign_dir,
            &k_sha,
            &d_sha,
            &vk,
            SdPrepareOptions {
                allow_non_empty: true,
                allow_unsigned_local: false,
            },
        )
        .is_ok());

        // Root and $HOME must always be rejected.
        assert!(is_forbidden_sd_target(Path::new("/")));
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let hc = std::fs::canonicalize(&home).unwrap_or_else(|_| PathBuf::from(home));
            assert!(is_forbidden_sd_target(&hc));
        }

        // Symlinked dest and symlinked dest/bin must be rejected.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = temp.path().join("outside");
            std::fs::create_dir(&outside).unwrap();

            let link_dest = temp.path().join("sd-link");
            symlink(&outside, &link_dest).unwrap();
            assert!(prepare_sd_dir_with_hashes_and_key(
                &zip_path,
                &sha,
                &link_dest,
                &k_sha,
                &d_sha,
                &vk,
                SdPrepareOptions::default(),
            )
            .is_err());

            let sd_bin_link = temp.path().join("sd-bin-link");
            std::fs::create_dir(&sd_bin_link).unwrap();
            symlink(&outside, sd_bin_link.join("bin")).unwrap();
            assert!(prepare_sd_dir_with_hashes_and_key(
                &zip_path,
                &sha,
                &sd_bin_link,
                &k_sha,
                &d_sha,
                &vk,
                SdPrepareOptions::default(),
            )
            .is_err());
            assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
        }
    }

    #[test]
    fn z11_family_verification_cross_family_rejection_and_prepare_sd() {
        let key = test_signing_key();
        let vk = key.verifying_key();
        let temp = tempfile::tempdir().unwrap();
        let mut boot = vec![0u8; 0x30];
        boot[0x20..0x28].copy_from_slice(b"\x66\x55\x99\xaaXNLX");

        let z11_path = temp.path().join("z11-signed.zip");
        let (z11_sha, z11_k, z11_d) = write_public_zip_with_model(
            &z11_path,
            b"UNA OS Z11 runtime",
            b"UNA OS Z11 recovery",
            &[("BOOT.bin", &boot)],
            Some(&key),
            Some("z11"),
        );

        // Z11 archive validates for z11, z11e, and z11j.
        for model in ["z11", "z11e", "z11j"] {
            verify_public_release_with_hashes_and_key(
                &z11_path,
                &z11_sha,
                model,
                &z11_k,
                &z11_d,
                &vk,
                ReleaseVerifyOptions::default(),
            )
            .unwrap();
        }

        // Cross-family rejection: Z11 manifest rejected for Z15 family models.
        for model in ["z15", "z15e", "z15j"] {
            let err = verify_public_release_with_hashes_and_key(
                &z11_path,
                &z11_sha,
                model,
                &z11_k,
                &z11_d,
                &vk,
                ReleaseVerifyOptions::default(),
            )
            .unwrap_err();
            assert!(err.to_string().contains("does not match requested model"));
        }

        // Cross-family rejection: Z15 manifest rejected for Z11 family models.
        let z15_path = temp.path().join("z15-signed.zip");
        let (z15_sha, z15_k, z15_d) = write_public_zip_with_model(
            &z15_path,
            b"UNA OS Z15 runtime",
            b"UNA OS Z15 recovery",
            &[("BOOT.bin", &boot)],
            Some(&key),
            Some("z15"),
        );
        for model in ["z11", "z11e", "z11j"] {
            let err = verify_public_release_with_hashes_and_key(
                &z15_path,
                &z15_sha,
                model,
                &z15_k,
                &z15_d,
                &vk,
                ReleaseVerifyOptions::default(),
            )
            .unwrap_err();
            assert!(err.to_string().contains("does not match requested model"));
        }

        // prepare_sd succeeds on a signed Z11 archive.
        let sd = temp.path().join("sd-z11");
        std::fs::create_dir(&sd).unwrap();
        let extracted = prepare_sd_dir_with_hashes_and_key(
            &z11_path,
            &z11_sha,
            &sd,
            &z11_k,
            &z11_d,
            &vk,
            SdPrepareOptions::default(),
        )
        .unwrap();
        assert_eq!(extracted.len(), 6);
        for file in SD_BOOT_FILES {
            assert!(sd.join(file).is_file(), "missing extracted {file}");
        }

        // Unsupported model in manifest fails when expected_model is None (prepare_sd).
        let bad_model_path = temp.path().join("s19-signed.zip");
        let (bad_sha, bad_k, bad_d) = write_public_zip_with_model(
            &bad_model_path,
            b"UNA OS Zynq runtime",
            b"UNA OS Zynq recovery",
            &[],
            Some(&key),
            Some("s19"),
        );
        let bad_sd = temp.path().join("sd-bad");
        std::fs::create_dir(&bad_sd).unwrap();
        let err = prepare_sd_dir_with_hashes_and_key(
            &bad_model_path,
            &bad_sha,
            &bad_sd,
            &bad_k,
            &bad_d,
            &vk,
            SdPrepareOptions::default(),
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("Unsupported signed manifest model"));
    }
}
