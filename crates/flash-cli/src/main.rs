use std::{
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::json;
use una_flash_core::{
    catalog::{
        catalog_origin, channel_rank, check_self_update, current_platform, default_cache_dir,
        download_esp32_artifact, download_manual_nand_release, download_verified_detailed,
        fetch_catalog, fetch_esp32_catalog, fetch_flash_releases, fetch_manual_nand_catalog,
        CURRENT_VERSION,
    },
    esp32::{
        enter_axe_bootloader, list_esp32_ports, ota_flash_axe_device, probe_axe_device,
        serial_flash_esp32s3, verify_esp32s3_image, Esp32ImageKind, UsbFlashPlan,
        DEFAULT_SERIAL_BAUD,
    },
    execute,
    release::{
        prepare_sd_dir_with_options, verify_public_release_with_options, ReleaseVerifyOptions,
        SdPrepareOptions,
    },
    Action, Request,
};

#[derive(Parser)]
#[command(
    version,
    about = "Install UNA OS (Antminer Z15 over SSH/SD) or UNA Axe (ESP32-S3 over HTTP OTA/USB-C)"
)]
struct Cli {
    #[command(subcommand)]
    action: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check the controller identity, NAND and release. Print the confirmation.
    Check(Connection),
    /// Install the checked release and archive legacy configuration files on this computer.
    Install {
        #[command(flatten)]
        connection: Connection,
        #[arg(long)]
        confirm: String,
        #[arg(long)]
        backup_dir: Option<PathBuf>,
    },
    /// Read the installation state from the controller.
    Status(Connection),
    /// Fetch the live unahash.com catalog and self-update metadata.
    Catalog {
        #[arg(long)]
        origin: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
    /// Download and SHA-256 verify a release artifact into the local cache.
    /// Defaults to manual-nand ZIP from catalog-v1.json when --model is given.
    Download {
        #[arg(long)]
        origin: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        release_id: Option<String>,
        /// Download a modular release from catalog-v2.json instead of catalog-v1.json.
        #[arg(long)]
        v2: bool,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        sha256: Option<String>,
        #[arg(long)]
        size: Option<u64>,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
    },
    /// Verify a public manual-NAND ZIP and safely extract boot files for a FAT32 SD card.
    PrepareSd {
        #[arg(long)]
        firmware: PathBuf,
        #[arg(long)]
        sha256: String,
        #[arg(long)]
        dest: PathBuf,
        /// Allow writing into a target directory that already contains non-UNA files.
        #[arg(long, default_value_t = false)]
        allow_non_empty: bool,
        /// Allow an unsigned local test archive without manifest.json + manifest.sig (unsafe).
        #[arg(long, default_value_t = false)]
        allow_unsigned_local: bool,
    },
    /// Check whether a newer UNA Flash release is published for this platform.
    CheckUpdate {
        #[arg(long)]
        origin: Option<String>,
    },
    /// Offline verification of a public manual-NAND ZIP release for catalog publication.
    VerifyPublicRelease {
        #[arg(long)]
        model: String,
        #[arg(long)]
        firmware: PathBuf,
        #[arg(long)]
        sha256: String,
        /// Allow an unsigned local test archive without manifest.json + manifest.sig (unsafe).
        #[arg(long, default_value_t = false)]
        allow_unsigned_local: bool,
    },
    /// Manage and flash UNA Axe (ESP32-S3 / Bitaxe / NerdQAxe++) devices via HTTP OTA or USB-C serial.
    Axe {
        #[command(subcommand)]
        action: AxeCommand,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AxeDownloadVariant {
    App,
    Merged,
    All,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AxeVerifyKind {
    App,
    Merged,
    Bootloader,
    PartitionTable,
}

impl From<AxeVerifyKind> for Esp32ImageKind {
    fn from(value: AxeVerifyKind) -> Self {
        match value {
            AxeVerifyKind::App => Self::App,
            AxeVerifyKind::Merged => Self::Merged,
            AxeVerifyKind::Bootloader => Self::Bootloader,
            AxeVerifyKind::PartitionTable => Self::PartitionTable,
        }
    }
}

#[derive(Subcommand)]
enum AxeCommand {
    /// List detected desktop serial ports (highlighting likely ESP32-S3 USB-C adapters).
    Ports,
    /// Probe a Bitaxe / NerdQAxe++ / UNA Axe device via GET /api/system/info.
    Info {
        #[arg(long)]
        host: String,
    },
    /// Reboot an Axe device into ESP32-S3 USB ROM bootloader mode via POST /api/v1/bootloader.
    Bootloader {
        #[arg(long)]
        host: String,
    },
    /// Fetch and strictly verify the signed /releases/una-axe.json catalog.
    Catalog {
        #[arg(long)]
        origin: Option<String>,
    },
    /// Download and SHA-256 verify UNA Axe release binaries into the local cache.
    Download {
        #[arg(long)]
        origin: Option<String>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        release_id: Option<String>,
        #[arg(long, value_enum, default_value_t = AxeDownloadVariant::App)]
        variant: AxeDownloadVariant,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
    },
    /// Offline validation of an ESP32-S3 binary header, partition table, and optional SHA-256.
    Verify {
        #[arg(long)]
        image: PathBuf,
        #[arg(long, value_enum, default_value_t = AxeVerifyKind::App)]
        kind: AxeVerifyKind,
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Verify and flash an ESP32-S3 app binary over HTTP POST /api/system/OTA.
    Ota {
        #[arg(long)]
        host: String,
        #[arg(long)]
        image: PathBuf,
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Verify and flash ESP32-S3 firmware over USB-C serial (Full Merged or NVS-Preserving 3-part).
    Usb {
        #[arg(long)]
        port: String,
        #[arg(long, default_value_t = DEFAULT_SERIAL_BAUD)]
        baud: u32,
        /// Full merged 16 MiB flash image written at 0x0 (resets NVS/settings).
        #[arg(long)]
        merged: Option<PathBuf>,
        /// Application image written at 0x20000 (requires --bootloader and --partition-table).
        #[arg(long)]
        app: Option<PathBuf>,
        /// Bootloader image written at 0x0 (for NVS-preserving 3-part flash).
        #[arg(long)]
        bootloader: Option<PathBuf>,
        /// Partition table image written at 0x8000 (for NVS-preserving 3-part flash).
        #[arg(long)]
        partition_table: Option<PathBuf>,
        /// Optional expected SHA-256 for --merged (in merged mode) or --app (in 3-part mode).
        #[arg(long)]
        sha256: Option<String>,
    },
}

#[derive(Args)]
struct Connection {
    #[arg(long)]
    host: String,
    #[arg(long, default_value_t = 22)]
    port: u16,
    #[arg(long, default_value = "root")]
    user: String,
    /// SSH login password (also reads UNA_SSH_PASSWORD environment variable).
    #[arg(long)]
    password: Option<String>,
    /// Read the SSH login password from standard input.
    #[arg(long)]
    password_stdin: bool,
    #[arg(long)]
    identity_file: Option<PathBuf>,
    #[arg(long)]
    known_hosts: Option<PathBuf>,
    #[arg(long)]
    firmware: PathBuf,
    #[arg(long)]
    sha256: String,
    /// Read the SSH key passphrase from standard input.
    #[arg(long)]
    passphrase_stdin: bool,
    /// Allow flashing an unsigned local test archive without manifest.json + manifest.sig (unsafe).
    #[arg(long, default_value_t = false)]
    allow_unsigned_local: bool,
}

fn resolve_origin(origin: Option<String>) -> String {
    origin
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(catalog_origin)
}

fn run(cli: Cli) -> Result<()> {
    match cli.action {
        Command::Catalog { origin, model } => {
            let origin = resolve_origin(origin);
            let mut manual_nand = fetch_manual_nand_catalog(&origin)?;
            let mut catalog = fetch_catalog(&origin)?;
            if let Some(ref model_id) = model {
                manual_nand = manual_nand.filter_by_model(model_id);
                catalog = catalog.filter_by_model(model_id);
            }
            let releases = fetch_flash_releases(&origin)?;
            let self_update = check_self_update(CURRENT_VERSION, current_platform(), &releases);
            let out = json!({
                "origin": origin,
                "model": model,
                "manual_nand": manual_nand,
                "catalog": catalog,
                "self_update": self_update,
            });
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        Command::Download {
            origin,
            model,
            channel,
            release_id,
            v2,
            url,
            sha256,
            size,
            cache_dir,
        } => {
            let dir = cache_dir.unwrap_or_else(default_cache_dir);
            let mut last_percent: Option<u64> = None;
            let mut on_progress = |done: u64, total: u64| {
                let pct = (done.saturating_mul(100)).checked_div(total).unwrap_or(0);
                if last_percent != Some(pct) {
                    last_percent = Some(pct);
                    eprintln!("downloading {done}/{total} ({pct}%)");
                }
            };
            if let (Some(url), Some(sha256), Some(size)) = (url, sha256, size) {
                let outcome =
                    download_verified_detailed(&url, &sha256, size, &dir, &mut on_progress)?;
                println!("{}", serde_json::to_string(&outcome)?);
                return Ok(());
            }
            ensure!(
                model.is_some() || release_id.is_some(),
                "Specify either --url/--sha256/--size or --model / --release-id"
            );
            let origin = resolve_origin(origin);
            if v2 {
                let catalog = fetch_catalog(&origin)?;
                let mut candidates: Vec<_> = catalog
                    .firmwares
                    .iter()
                    .filter(|fw| {
                        model
                            .as_deref()
                            .is_none_or(|m| fw.matches_model(m, &catalog.models))
                            && release_id.as_deref().is_none_or(|id| fw.id == id)
                            && channel
                                .as_deref()
                                .is_none_or(|ch| fw.channel.eq_ignore_ascii_case(ch))
                    })
                    .collect();
                if channel.is_none() && release_id.is_none() {
                    candidates.sort_by_key(|fw| channel_rank(&fw.channel));
                }
                let fw = candidates
                    .first()
                    .context("No matching v2 firmware release found in catalog-v2.json")?;
                let outcome = download_verified_detailed(
                    &fw.url,
                    &fw.sha256,
                    fw.size,
                    &dir,
                    &mut on_progress,
                )?;
                let out = json!({
                    "source": "catalog-v2",
                    "id": fw.id,
                    "version": fw.version,
                    "channel": fw.channel,
                    "kind": fw.kind,
                    "url": fw.url,
                    "path": outcome.path,
                    "sha256": outcome.sha256,
                    "size": outcome.size,
                    "cached": outcome.cached,
                });
                println!("{}", serde_json::to_string(&out)?);
                return Ok(());
            }
            let catalog = fetch_manual_nand_catalog(&origin)?;
            let mut candidates: Vec<_> = catalog
                .releases
                .iter()
                .filter(|r| {
                    model.as_deref().is_none_or(|m| r.matches_model(m))
                        && release_id.as_deref().is_none_or(|id| r.id == id)
                        && channel
                            .as_deref()
                            .is_none_or(|ch| r.channel.eq_ignore_ascii_case(ch))
                })
                .collect();
            if channel.is_none() && release_id.is_none() {
                candidates.sort_by_key(|r| channel_rank(&r.channel));
            }
            let release = candidates
                .first()
                .context("No matching manual-nand release found in catalog-v1.json")?;
            let outcome = download_manual_nand_release(release, &dir, &mut on_progress)?;
            let out = json!({
                "source": "catalog-v1",
                "id": release.id,
                "model": release.model_id,
                "version": release.version,
                "channel": release.channel,
                "kind": release.kind,
                "url": release.url,
                "path": outcome.path,
                "sha256": outcome.sha256,
                "size": outcome.size,
                "cached": outcome.cached,
            });
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        Command::PrepareSd {
            firmware,
            sha256,
            dest,
            allow_non_empty,
            allow_unsigned_local,
        } => {
            let files = prepare_sd_dir_with_options(
                &firmware,
                &sha256,
                &dest,
                SdPrepareOptions {
                    allow_non_empty,
                    allow_unsigned_local,
                },
            )?;
            let out = json!({
                "ok": true,
                "dest": dest,
                "files": files,
            });
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        Command::CheckUpdate { origin } => {
            let origin = resolve_origin(origin);
            let releases = fetch_flash_releases(&origin)?;
            let info = check_self_update(CURRENT_VERSION, current_platform(), &releases);
            println!("{}", serde_json::to_string(&info)?);
            Ok(())
        }
        Command::VerifyPublicRelease {
            model,
            firmware,
            sha256,
            allow_unsigned_local,
        } => {
            verify_public_release_with_options(
                &firmware,
                &sha256,
                &model,
                ReleaseVerifyOptions {
                    allow_unsigned_local,
                },
            )?;
            let out = json!({
                "ok": true,
                "model": model,
                "sha256": sha256.to_ascii_lowercase(),
            });
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        Command::Axe { action } => run_axe(action),
        action => run_device(action),
    }
}

fn run_axe(action: AxeCommand) -> Result<()> {
    match action {
        AxeCommand::Ports => {
            let ports = list_esp32_ports()?;
            println!("{}", serde_json::to_string(&ports)?);
            Ok(())
        }
        AxeCommand::Info { host } => {
            let info = probe_axe_device(&host)?;
            println!("{}", serde_json::to_string(&info)?);
            Ok(())
        }
        AxeCommand::Bootloader { host } => {
            enter_axe_bootloader(&host)?;
            let out = json!({
                "ok": true,
                "host": host,
                "action": "bootloader",
            });
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        AxeCommand::Catalog { origin } => {
            let origin = resolve_origin(origin);
            let catalog = fetch_esp32_catalog(&origin)?;
            let out = json!({
                "origin": origin,
                "catalog": catalog,
            });
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        AxeCommand::Download {
            origin,
            channel,
            release_id,
            variant,
            cache_dir,
        } => {
            let origin = resolve_origin(origin);
            let dir = cache_dir.unwrap_or_else(default_cache_dir);
            let catalog = fetch_esp32_catalog(&origin)?;
            let mut candidates: Vec<_> = catalog
                .releases
                .iter()
                .filter(|r| {
                    release_id.as_deref().is_none_or(|id| r.id == id)
                        && channel
                            .as_deref()
                            .is_none_or(|ch| r.channel.eq_ignore_ascii_case(ch))
                })
                .collect();
            if channel.is_none() && release_id.is_none() {
                candidates.sort_by_key(|r| channel_rank(&r.channel));
            }
            let release = candidates
                .first()
                .context("No matching UNA Axe release found in una-axe.json")?;

            let download_one = |name: &str, art: &una_flash_core::catalog::Esp32Artifact| {
                let mut last_pct: Option<u64> = None;
                download_esp32_artifact(art, &dir, |done, total| {
                    let pct = done.saturating_mul(100).checked_div(total).unwrap_or(0);
                    if last_pct != Some(pct) {
                        last_pct = Some(pct);
                        eprintln!("downloading {name} {done}/{total} ({pct}%)");
                    }
                })
            };

            let out = match variant {
                AxeDownloadVariant::App => {
                    let outcome = download_one("app", &release.app)?;
                    json!({
                        "source": "una-axe",
                        "id": release.id,
                        "version": release.version,
                        "channel": release.channel,
                        "variant": "app",
                        "url": release.app.url,
                        "path": outcome.path,
                        "sha256": outcome.sha256,
                        "size": outcome.size,
                        "cached": outcome.cached,
                    })
                }
                AxeDownloadVariant::Merged => {
                    let outcome = download_one("merged", &release.merged)?;
                    json!({
                        "source": "una-axe",
                        "id": release.id,
                        "version": release.version,
                        "channel": release.channel,
                        "variant": "merged",
                        "url": release.merged.url,
                        "path": outcome.path,
                        "sha256": outcome.sha256,
                        "size": outcome.size,
                        "cached": outcome.cached,
                    })
                }
                AxeDownloadVariant::All => {
                    let app = download_one("app", &release.app)?;
                    let merged = download_one("merged", &release.merged)?;
                    let bootloader = match &release.bootloader {
                        Some(art) => Some(download_one("bootloader", art)?),
                        None => None,
                    };
                    let partition_table = match &release.partition_table {
                        Some(art) => Some(download_one("partition-table", art)?),
                        None => None,
                    };
                    json!({
                        "source": "una-axe",
                        "id": release.id,
                        "version": release.version,
                        "channel": release.channel,
                        "variant": "all",
                        "app": app,
                        "merged": merged,
                        "bootloader": bootloader,
                        "partition_table": partition_table,
                    })
                }
            };
            println!("{}", serde_json::to_string(&out)?);
            Ok(())
        }
        AxeCommand::Verify {
            image,
            kind,
            sha256,
        } => {
            let verified = verify_esp32s3_image(&image, kind.into(), sha256.as_deref())?;
            println!("{}", serde_json::to_string(&verified)?);
            Ok(())
        }
        AxeCommand::Ota {
            host,
            image,
            sha256,
        } => {
            let mut last_pct: Option<u64> = None;
            let report = ota_flash_axe_device(&host, &image, sha256.as_deref(), |done, total| {
                let pct = done.saturating_mul(100).checked_div(total).unwrap_or(0);
                if last_pct != Some(pct) {
                    last_pct = Some(pct);
                    eprintln!("ota {done}/{total} ({pct}%)");
                }
            })?;
            println!("{}", serde_json::to_string(&report)?);
            Ok(())
        }
        AxeCommand::Usb {
            port,
            baud,
            merged,
            app,
            bootloader,
            partition_table,
            sha256,
        } => {
            let plan = match (merged, app, bootloader, partition_table) {
                (Some(merged_path), None, None, None) => UsbFlashPlan::Merged {
                    merged_path,
                    expected_sha256: sha256,
                },
                (None, Some(app_path), Some(bootloader_path), Some(partition_table_path)) => {
                    UsbFlashPlan::PreserveNvs {
                        bootloader_path,
                        partition_table_path,
                        app_path,
                        expected_app_sha256: sha256,
                    }
                }
                _ => {
                    bail!(
                        "Specify either --merged <merged.bin> OR all three of --app <app.bin> --bootloader <bl.bin> --partition-table <pt.bin>"
                    );
                }
            };
            let mut last_stage = String::new();
            let mut last_pct: Option<u64> = None;
            let report = serial_flash_esp32s3(&port, baud, &plan, |stage, done, total| {
                let pct = done.saturating_mul(100).checked_div(total).unwrap_or(0);
                if last_stage != stage || last_pct != Some(pct) {
                    last_stage = stage.to_owned();
                    last_pct = Some(pct);
                    eprintln!("{stage} {done}/{total} ({pct}%)");
                }
            })?;
            println!("{}", serde_json::to_string(&report)?);
            Ok(())
        }
    }
}

fn run_device(command: Command) -> Result<()> {
    let (action, opts, confirm, backup_dir) = match command {
        Command::Check(opts) => (Action::Check, opts, None, None),
        Command::Status(opts) => (Action::Status, opts, None, None),
        Command::Install {
            connection,
            confirm,
            backup_dir,
        } => (Action::Install, connection, Some(confirm), backup_dir),
        _ => unreachable!(),
    };
    let backup_dir = match (action, backup_dir) {
        (_, Some(directory)) => directory,
        (Action::Install, None) => std::env::home_dir()
            .context("Specify --backup-dir")?
            .join(".local/state/una-flash/backups"),
        _ => PathBuf::new(),
    };
    ensure!(
        !(opts.passphrase_stdin && opts.password_stdin),
        "Specify at most one of --passphrase-stdin and --password-stdin"
    );
    let read_stdin_secret = |label: &str| -> Result<String> {
        let mut value = String::new();
        io::stdin().lock().take(16385).read_to_string(&mut value)?;
        if value.len() > 16384 {
            bail!("{label} too long");
        }
        if value.ends_with('\n') {
            value.pop();
            if value.ends_with('\r') {
                value.pop();
            }
        }
        Ok(value)
    };
    let passphrase = if opts.passphrase_stdin {
        Some(read_stdin_secret("Key passphrase")?)
    } else {
        None
    };
    let password = if opts.password_stdin {
        Some(read_stdin_secret("SSH password")?)
    } else {
        opts.password.or_else(|| {
            std::env::var("UNA_SSH_PASSWORD")
                .ok()
                .filter(|s| !s.is_empty())
        })
    };
    let result = execute(
        &Request {
            action,
            host: opts.host,
            port: opts.port,
            username: opts.user,
            password,
            identity_file: opts.identity_file.filter(|p| !p.as_os_str().is_empty()),
            known_hosts: opts.known_hosts.filter(|p| !p.as_os_str().is_empty()),
            firmware: opts.firmware,
            sha256: opts.sha256,
            confirm,
            backup_dir,
            passphrase,
            allow_unsigned_local: opts.allow_unsigned_local,
        },
        |stage| eprintln!("{stage}"),
    )?;
    println!("{}", serde_json::to_string(&result)?);
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
