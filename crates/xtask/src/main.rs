//! Release packaging; all runtime binaries come from the same locked Cargo workspace.
mod notices;
use anyhow::{bail, ensure, Context, Result};
use flate2::{write::GzEncoder, Compression};
use std::collections::BTreeSet;
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const VERSION: &str = env!("CARGO_PKG_VERSION");
struct Entry {
    path: String,
    data: Vec<u8>,
    mode: u32,
}
impl Entry {
    fn file(path: impl Into<String>, source: &Path, mode: u32) -> Result<Self> {
        Ok(Self {
            path: path.into(),
            data: fs::read(source).with_context(|| source.display().to_string())?,
            mode,
        })
    }
    fn text(path: &str, data: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            data: data.into().into_bytes(),
            mode: 0o644,
        }
    }
}

fn tar_header(kind: tar::EntryType, mode: u32, size: usize) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_mode(mode);
    header.set_size(size as u64);
    header.set_entry_type(kind);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header
}

fn targz(out: impl Write, entries: &[Entry]) -> Result<()> {
    let mut tar = tar::Builder::new(GzEncoder::new(out, Compression::default()));
    let mut dirs = BTreeSet::new();
    for entry in entries {
        for dir in Path::new(&entry.path).ancestors().skip(1) {
            if !dir.as_os_str().is_empty() {
                dirs.insert(dir);
            }
        }
    }
    for dir in dirs {
        let mut h = tar_header(tar::EntryType::Directory, 0o755, 0);
        tar.append_data(&mut h, dir, std::io::empty())?;
    }
    for e in entries {
        let mut h = tar_header(tar::EntryType::Regular, e.mode, e.data.len());
        tar.append_data(&mut h, &e.path, &*e.data)?;
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

fn archive(out: File, entries: &[Entry]) -> Result<()> {
    let mut writer = ZipWriter::new(out);
    for e in entries {
        writer.start_file(
            &e.path,
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .unix_permissions(e.mode),
        )?;
        writer.write_all(&e.data)?;
    }
    writer.finish()?;
    Ok(())
}

// Debian binary packages wrap specific tarballs in a SysV ar container.
fn ar_entry(out: &mut File, name: &str, data: &[u8]) -> Result<()> {
    let header = format!(
        "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}\x60\n",
        format!("{name}/"),
        0,
        0,
        0,
        "100644",
        data.len()
    );
    ensure!(header.len() == 60, "invalid ar member name or size");
    out.write_all(header.as_bytes())?;
    out.write_all(data)?;
    if data.len() % 2 == 1 {
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn deb(out: File, arch: &str, stage: &[Entry]) -> Result<()> {
    let mut out = out;
    let control = format!("Package: una-flash\nVersion: {VERSION}\nArchitecture: {arch}\nSection: utils\nPriority: optional\nMaintainer: UNA Flash maintainers\nDepends: libc6 (>= 2.28), libgcc-s1, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libxcursor1, libxrandr2, libxi6, libgl1, libegl1\nDescription: UNA Flash graphical firmware installer for Antminer Z15 / Z15e / Z15j\n");
    let mut fields = Vec::new();
    targz(&mut fields, &[Entry::text("control", control)])?;
    let mut data = Vec::new();
    targz(&mut data, stage)?;
    out.write_all(b"!<arch>\n")?;
    ar_entry(&mut out, "debian-binary", b"2.0\n")?;
    ar_entry(&mut out, "control.tar.gz", &fields)?;
    ar_entry(&mut out, "data.tar.gz", &data)
}

fn gather_tree(dir: &Path, prefix: &str, entries: &mut Vec<Entry>) -> Result<()> {
    let mut children = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    children.sort_by_key(|e| e.file_name());
    for child in children {
        let name = format!("{prefix}/{}", child.file_name().to_string_lossy());
        let kind = child.file_type()?;
        if kind.is_dir() {
            gather_tree(&child.path(), &name, entries)?;
        } else if kind.is_file() {
            let mode = if name.contains("/MacOS/") {
                0o755
            } else {
                0o644
            };
            entries.push(Entry::file(name, &child.path(), mode)?);
        } else {
            bail!("unexpected bundle resource: {name}");
        }
    }
    Ok(())
}

fn macos(root: &Path, release: &Path, out: File) -> Result<()> {
    let stage = tempfile::tempdir()?;
    let app = stage.path().join("UNA Flash.app");
    let contents = app.join("Contents");
    let bin = contents.join("MacOS");
    let resources = contents.join("Resources");
    fs::create_dir_all(&bin)?;
    fs::create_dir_all(&resources)?;
    fs::copy(release.join("una-flash-ui"), bin.join("UNAFlash"))?;
    fs::copy(
        root.join("crates/una-flash-ui/assets/AppIcon.icns"),
        resources.join("AppIcon.icns"),
    )?;
    fs::write(
        contents.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>UNA Flash</string>
<key>CFBundleExecutable</key><string>UNAFlash</string>
<key>CFBundleIdentifier</key><string>com.unahash.una-flash</string>
<key>CFBundleIconFile</key><string>AppIcon</string>
<key>CFBundleVersion</key><string>2</string><key>CFBundleShortVersionString</key><string>{VERSION}</string>
<key>CFBundlePackageType</key><string>APPL</string><key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSLocalNetworkUsageDescription</key><string>Подключение к выбранному ASIC по SSH.</string>
</dict></plist>"#
        ),
    )?;
    if let Some(rcodesign) = env::var_os("RCODESIGN") {
        ensure!(
            Command::new(rcodesign)
                .args(["sign", "--timestamp-url", "none"])
                .arg(&app)
                .status()?
                .success(),
            "ad hoc bundle signing failed"
        );
    } else {
        ensure!(
            Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(&app)
                .status()?
                .success(),
            "ad hoc signing failed"
        );
        ensure!(
            Command::new("codesign")
                .args(["--verify", "--strict", "--deep"])
                .arg(&app)
                .status()?
                .success(),
            "bundle verification failed"
        );
    }
    let mut entries = Vec::new();
    gather_tree(&app, "UNA Flash.app", &mut entries)?;
    archive(out, &entries)
}

fn verify_public_release_cmd(args: &mut impl Iterator<Item = String>) -> Result<()> {
    const USAGE: &str = "usage: cargo run -p xtask -- verify-public-release --model <MODEL> --firmware <PATH> --sha256 <SHA256> [--allow-unsigned-local]";
    let mut model: Option<String> = None;
    let mut firmware: Option<PathBuf> = None;
    let mut sha256: Option<String> = None;
    let mut allow_unsigned_local = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--allow-unsigned-local" => {
                allow_unsigned_local = true;
            }
            "--model" => {
                let val = args.next().context("missing value for --model")?;
                model = Some(val);
            }
            "--firmware" => {
                let val = args.next().context("missing value for --firmware")?;
                firmware = Some(PathBuf::from(val));
            }
            "--sha256" => {
                let val = args.next().context("missing value for --sha256")?;
                sha256 = Some(val);
            }
            other => {
                if let Some(val) = other.strip_prefix("--model=") {
                    model = Some(val.to_owned());
                } else if let Some(val) = other.strip_prefix("--firmware=") {
                    firmware = Some(PathBuf::from(val));
                } else if let Some(val) = other.strip_prefix("--sha256=") {
                    sha256 = Some(val.to_owned());
                } else {
                    bail!("unexpected argument '{other}'\n{USAGE}");
                }
            }
        }
    }

    let model = model.context(format!("missing --model\n{USAGE}"))?;
    let firmware = firmware.context(format!("missing --firmware\n{USAGE}"))?;
    let sha256 = sha256.context(format!("missing --sha256\n{USAGE}"))?;

    una_flash_core::verify_public_release_with_options(
        &firmware,
        &sha256,
        &model,
        una_flash_core::ReleaseVerifyOptions {
            allow_unsigned_local,
        },
    )?;

    let out = serde_json::json!({
        "ok": true,
        "model": model,
        "sha256": sha256.to_ascii_lowercase(),
    });
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}

fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut args = env::args().skip(1);
    let Some(target) = args.next() else {
        bail!(
            "usage:\n  cargo run -p xtask -- TARGET [release-output-dir] (build the target in release mode first)\n  cargo run -p xtask -- notices TARGET DEST\n  cargo run -p xtask -- verify-public-release --model <MODEL> --firmware <PATH> --sha256 <SHA256> [--allow-unsigned-local]"
        )
    };
    if target == "-h" || target == "--help" {
        println!(
            "usage:\n  cargo run -p xtask -- TARGET [release-output-dir]\n  cargo run -p xtask -- notices TARGET DEST\n  cargo run -p xtask -- verify-public-release --model <MODEL> --firmware <PATH> --sha256 <SHA256> [--allow-unsigned-local]"
        );
        return Ok(());
    }
    if target == "notices" {
        let triple = args.next().context("missing target")?;
        let dest = args.next().context("missing output file")?;
        fs::write(dest, notices::generate(root, &triple)?)?;
        return Ok(());
    }
    if target == "verify-public-release" {
        return verify_public_release_cmd(&mut args);
    }
    let outdir = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("dist/releases").join(VERSION));
    ensure!(args.next().is_none(), "unexpected arguments");
    let releases = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let bin = releases.join(&target).join("release");
    let (platform, arch) = match &*target {
        "x86_64-unknown-linux-gnu" => ("Linux", "x86_64"),
        "aarch64-unknown-linux-gnu" => ("Linux", "aarch64"),
        "x86_64-apple-darwin" => ("macOS", "x86_64"),
        "aarch64-apple-darwin" => ("macOS", "arm64"),
        "x86_64-pc-windows-gnu" | "x86_64-pc-windows-gnullvm" | "x86_64-pc-windows-msvc" => {
            ("windows", "x64")
        }
        _ => bail!("unsupported desktop target {target}"),
    };
    fs::create_dir_all(&outdir)?;
    let ext = if platform == "Linux" { "tar.gz" } else { "zip" };
    let output = outdir.join(format!("UNA-Flash-{VERSION}-{platform}-{arch}.{ext}"));
    let mut temporary = tempfile::NamedTempFile::new_in(&outdir)?;
    if platform == "macOS" {
        macos(root, &bin, temporary.reopen()?)?;
    } else if platform == "windows" {
        let entries = vec![Entry::file(
            "UNA Flash.exe",
            &bin.join("una-flash-ui.exe"),
            0o755,
        )?];
        archive(temporary.reopen()?, &entries)?;
    } else {
        let mut entries = vec![Entry::file(
            "UNA-Flash/UNA-Flash",
            &bin.join("una-flash-ui"),
            0o755,
        )?];
        targz(temporary.as_file_mut(), &entries)?;
        let deb_arch = if arch == "aarch64" { "arm64" } else { "amd64" };
        entries[0].path = "usr/bin/una-flash".into();
        entries.push(Entry::file(
            "usr/share/icons/hicolor/256x256/apps/una-flash.png",
            &root.join("crates/una-flash-ui/assets/una-flash-256.png"),
            0o644,
        )?);
        entries.push(Entry::text(
            "usr/share/applications/una-flash.desktop",
            "[Desktop Entry]\nType=Application\nName=UNA Flash\nExec=una-flash\nIcon=una-flash\nTerminal=false\nCategories=System;\n",
        ));
        let dpkg = outdir.join(format!("una-flash_{VERSION}_{deb_arch}.deb"));
        let tmp = tempfile::NamedTempFile::new_in(&outdir)?;
        deb(tmp.reopen()?, deb_arch, &entries)?;
        tmp.persist(&dpkg)?;
        println!("{}", dpkg.display());
    }
    temporary.persist(&output)?;
    println!("{}", output.display());
    Ok(())
}
