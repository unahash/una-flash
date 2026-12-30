//! Self-contained native Linux MTD NAND helper for UNA Flash.
//! Zero external dependencies beyond libc, sha2, and hex — no C compiler needed.

use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

const EXPECTED_WRITE_SIZE: u64 = 2048;
const EXPECTED_ERASE_SIZE: u64 = 131072;
const EXPECTED_MTD1_SIZE: u64 = 33_554_432;
const IO_CHUNK: usize = 64 * 1024;

// Distinct exit codes so device.sh can report restored vs restore_failed accurately.
const EXIT_ERROR: u8 = 1;
const EXIT_RESTORED: u8 = 10;
const EXIT_RESTORE_FAILED: u8 = 11;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct EraseInfoUser {
    start: u32,
    length: u32,
}

// Linux <mtd/mtd-abi.h>: #define MEMERASE _IOW('M', 2, struct erase_info_user)
const MEMERASE: u64 = 0x4008_4d02;

#[derive(Debug)]
struct HelperError {
    code: u8,
    message: String,
}

impl HelperError {
    fn preflight(msg: impl Into<String>) -> Self {
        Self {
            code: EXIT_ERROR,
            message: msg.into(),
        }
    }
    fn with_code(code: u8, msg: impl Into<String>) -> Self {
        Self {
            code,
            message: msg.into(),
        }
    }
}

impl From<io::Error> for HelperError {
    fn from(err: io::Error) -> Self {
        Self::preflight(err.to_string())
    }
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.into())
}

fn validate_sha256_hex(s: &str, label: &str) -> Result<String, HelperError> {
    let trimmed = s.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HelperError::preflight(format!(
            "invalid {label} SHA-256 hex digest"
        )));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Extracts `mtdN` from `/dev/mtdN`, rejecting anything else.
fn mtd_name(path: &Path) -> io::Result<&str> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| invalid(format!("invalid MTD device path {}", path.display())))?;
    match name.strip_prefix("mtd") {
        Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(name)
        }
        _ => Err(invalid(format!(
            "{} is not an mtd<N> device",
            path.display()
        ))),
    }
}

fn sysfs_string(name: &str, field: &str) -> io::Result<String> {
    let p = format!("/sys/class/mtd/{name}/{field}");
    fs::read_to_string(&p)
        .map_err(|e| io::Error::new(e.kind(), format!("read {p}: {e}")))
        .map(|s| s.trim().to_owned())
}

fn sysfs_u64(name: &str, field: &str) -> io::Result<u64> {
    sysfs_string(name, field)?
        .parse()
        .map_err(|e| invalid(format!("parse /sys/class/mtd/{name}/{field}: {e}")))
}

fn hash_reader<R: Read>(src: &mut R, limit: Option<u64>) -> io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; IO_CHUNK];
    let mut total = 0u64;
    loop {
        let want = match limit {
            Some(max) => {
                let remaining = max.saturating_sub(total);
                if remaining == 0 {
                    break;
                }
                usize::try_from(remaining)
                    .unwrap_or(buf.len())
                    .min(buf.len())
            }
            None => buf.len(),
        };
        let n = src.read(&mut buf[..want])?;
        if n == 0 {
            if let Some(max) = limit {
                if total < max {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("input ended after {total} of {max} bytes"),
                    ));
                }
            }
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn hash_file(path: &Path, limit: Option<u64>) -> io::Result<(String, u64)> {
    let mut file = File::open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", path.display())))?;
    hash_reader(&mut file, limit)
}

/// Compute the expected SHA-256 of an entire NAND partition of `partition_size` bytes
/// after programming `src` (padding any trailing bytes up to `partition_size` with `0xff`).
fn hash_reader_padded<R: Read>(src: &mut R, partition_size: u64) -> io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; IO_CHUNK];
    let mut total = 0u64;
    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| invalid("input size overflow"))?;
        if total > partition_size {
            return Err(invalid(format!(
                "input size exceeds partition capacity {partition_size}"
            )));
        }
        hasher.update(&buf[..n]);
    }
    if total == 0 {
        return Err(invalid("input image is empty"));
    }
    let pad_buf = [0xffu8; IO_CHUNK];
    let mut remaining = partition_size - total;
    while remaining > 0 {
        let chunk = usize::try_from(remaining)
            .unwrap_or(pad_buf.len())
            .min(pad_buf.len());
        hasher.update(&pad_buf[..chunk]);
        remaining -= chunk as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

#[cfg(any(target_os = "linux", test))]
fn partition_hash_padded(path: &Path, partition_size: u64) -> io::Result<(String, u64)> {
    let mut file = File::open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", path.display())))?;
    hash_reader_padded(&mut file, partition_size)
}

fn dump_stream<R: Read, W: Write>(src: &mut R, dst: &mut W, bytes: u64) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; IO_CHUNK];
    let mut remaining = bytes;
    while remaining > 0 {
        let want = usize::try_from(remaining)
            .unwrap_or(buf.len())
            .min(buf.len());
        let n = src.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "input ended after {} of {bytes} bytes",
                    bytes.saturating_sub(remaining)
                ),
            ));
        }
        dst.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    dst.flush()?;
    Ok(hex::encode(hasher.finalize()))
}

/// Fills `page` (len == write size) from `src`, looping on short reads, never
/// reading more than `remaining` bytes. Pads the rest with 0xff and returns
/// the number of data bytes read.
fn fill_page<R: Read>(src: &mut R, page: &mut [u8], remaining: u64) -> io::Result<usize> {
    page.fill(0xff);
    let want = usize::try_from(remaining)
        .unwrap_or(usize::MAX)
        .min(page.len());
    let mut got = 0;
    while got < want {
        let n = src.read(&mut page[got..want])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(got)
}

/// Streams `image_bytes` from `src` in `write_size` pages, skipping all-0xff
/// pages. Calls `emit(offset, page)` for each page to program. Returns pages emitted.
fn stream_pages<R: Read>(
    src: &mut R,
    image_bytes: u64,
    write_size: usize,
    mut emit: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<u64> {
    let mut page = vec![0xffu8; write_size];
    let mut total = 0u64;
    let mut index = 0u64;
    let mut written = 0u64;
    while total < image_bytes {
        let got = fill_page(src, &mut page, image_bytes - total)?;
        if got == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("image ended after {total} of {image_bytes} bytes"),
            ));
        }
        total += got as u64;
        if !page.iter().all(|b| *b == 0xff) {
            emit(index * write_size as u64, &page)?;
            written += 1;
        }
        index += 1;
    }
    Ok(written)
}

fn check_mtd_health(name: &str) -> io::Result<()> {
    let bad_blocks = sysfs_u64(name, "bad_blocks")?;
    let ecc_failures = sysfs_u64(name, "ecc_failures")?;
    if bad_blocks != 0 || ecc_failures != 0 {
        return Err(invalid(format!(
            "unhealthy NAND on {name}: bad_blocks={bad_blocks} ecc_failures={ecc_failures}"
        )));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux_mtd {
    use super::*;
    use std::{
        fs::OpenOptions,
        io::{Seek, SeekFrom},
        os::unix::{fs::FileTypeExt, io::AsRawFd},
    };

    pub struct Geometry {
        pub name: String,
        pub size: u64,
        pub erase_size: u64,
        pub write_size: u64,
    }

    pub fn validate_device_geometry(
        device_path: &Path,
        require_exact_sizes: Option<(u64, u64)>,
    ) -> io::Result<Geometry> {
        let name = mtd_name(device_path)?;
        let meta = fs::metadata(device_path).map_err(|e| {
            io::Error::new(e.kind(), format!("stat {}: {e}", device_path.display()))
        })?;
        if !meta.file_type().is_char_device() {
            return Err(invalid(format!(
                "{} is not a character device",
                device_path.display()
            )));
        }
        let kind = sysfs_string(name, "type")?;
        if kind != "nand" {
            return Err(invalid(format!(
                "{name} type is {kind:?}, expected \"nand\""
            )));
        }
        let size = sysfs_u64(name, "size")?;
        let erase_size = sysfs_u64(name, "erasesize")?;
        let write_size = sysfs_u64(name, "writesize")?;
        if size == 0 || erase_size == 0 || write_size == 0 {
            return Err(invalid(format!("{name} has zero geometry")));
        }
        if size % erase_size != 0 || erase_size % write_size != 0 {
            return Err(invalid(format!(
                "{name} geometry misaligned: size={size} erase={erase_size} write={write_size}"
            )));
        }
        if let Some((want_write, want_erase)) = require_exact_sizes {
            if write_size != want_write || erase_size != want_erase {
                return Err(invalid(format!(
                    "{name} unqualified geometry: writesize={write_size} erasesize={erase_size}"
                )));
            }
        }
        check_mtd_health(name)?;
        Ok(Geometry {
            name: name.to_owned(),
            size,
            erase_size,
            write_size,
        })
    }

    pub fn check_geometry() -> Result<(), HelperError> {
        for slot in ["mtd0", "mtd1", "mtd4"] {
            let dev = format!("/dev/{slot}");
            let geom = validate_device_geometry(
                Path::new(&dev),
                Some((EXPECTED_WRITE_SIZE, EXPECTED_ERASE_SIZE)),
            )
            .map_err(|e| HelperError::preflight(e.to_string()))?;
            if slot == "mtd1" && geom.size != EXPECTED_MTD1_SIZE {
                return Err(HelperError::preflight(format!(
                    "mtd1 unexpected size {} (expected {EXPECTED_MTD1_SIZE})",
                    geom.size
                )));
            }
        }
        println!("ok");
        Ok(())
    }

    fn erase_and_program(
        device_path: &Path,
        geom: &Geometry,
        image_path: &Path,
        image_bytes: u64,
        expected_partition_sha256: &str,
    ) -> io::Result<(u64, u64)> {
        let erase_len = u32::try_from(geom.erase_size)
            .map_err(|_| invalid(format!("erase size {} exceeds u32", geom.erase_size)))?;
        let page_len = usize::try_from(geom.write_size)
            .map_err(|_| invalid(format!("write size {} exceeds usize", geom.write_size)))?;

        let mut image = File::open(image_path)
            .map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", image_path.display())))?;
        let mut nand = OpenOptions::new()
            .read(true)
            .write(true)
            .open(device_path)
            .map_err(|e| {
                io::Error::new(e.kind(), format!("open {}: {e}", device_path.display()))
            })?;

        let mut blocks_erased = 0u64;
        let mut offset = 0u64;
        while offset < geom.size {
            let info = EraseInfoUser {
                start: u32::try_from(offset)
                    .map_err(|_| invalid(format!("erase offset {offset:#x} exceeds u32")))?,
                length: erase_len,
            };
            // SAFETY: `nand` is a live fd for the geometry-checked MTD char device and
            // `info` is a valid `#[repr(C)]` erase_info_user covering one aligned block.
            let rc = unsafe {
                libc::ioctl(
                    nand.as_raw_fd(),
                    MEMERASE as _,
                    &info as *const EraseInfoUser,
                )
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                return Err(io::Error::new(
                    err.kind(),
                    format!("MEMERASE {} at {offset:#x}: {err}", geom.name),
                ));
            }
            blocks_erased += 1;
            offset += geom.erase_size;
        }

        image.seek(SeekFrom::Start(0))?;
        let pages_written = stream_pages(&mut image, image_bytes, page_len, |off, page| {
            nand.seek(SeekFrom::Start(off))?;
            nand.write_all(page).map_err(|e| {
                io::Error::new(e.kind(), format!("write {} at {off:#x}: {e}", geom.name))
            })
        })?;

        // No `fsync(2)` here: Linux `mtdchar` has no `.fsync` and returns EINVAL.
        // SAFETY: `sync` takes no arguments and has no memory-safety preconditions.
        unsafe { libc::sync() };

        // Full readback verification of the entire partition.
        nand.seek(SeekFrom::Start(0))?;
        let (actual_hash, _) = hash_reader(&mut nand, Some(geom.size))?;
        check_mtd_health(&geom.name)?;
        if actual_hash != expected_partition_sha256 {
            return Err(invalid(format!(
                "readback SHA-256 mismatch on {}: got {actual_hash}, expected {expected_partition_sha256}",
                geom.name
            )));
        }

        Ok((blocks_erased, pages_written))
    }

    pub fn flash(
        device_path: &Path,
        image_path: &Path,
        expected_image_sha256: &str,
        expected_partition_sha256: &str,
        backup_path: Option<&Path>,
    ) -> Result<(), HelperError> {
        let want_img = validate_sha256_hex(expected_image_sha256, "image")?;
        let want_part = validate_sha256_hex(expected_partition_sha256, "partition")?;
        let geom = validate_device_geometry(
            device_path,
            Some((EXPECTED_WRITE_SIZE, EXPECTED_ERASE_SIZE)),
        )?;

        let (actual_img_sha, img_bytes) = hash_file(image_path, None)?;
        if img_bytes == 0 || img_bytes > geom.size {
            return Err(HelperError::preflight(format!(
                "image size {img_bytes} does not fit {} capacity {}",
                geom.name, geom.size
            )));
        }
        if actual_img_sha != want_img {
            return Err(HelperError::preflight(format!(
                "image SHA-256 mismatch: got {actual_img_sha}, expected {want_img}"
            )));
        }

        let backup_info = match backup_path {
            Some(bp) if bp.exists() => {
                let (bsha_padded, bbytes) = partition_hash_padded(bp, geom.size).map_err(|e| {
                    HelperError::preflight(format!("invalid backup {}: {e}", bp.display()))
                })?;
                Some((bp, bsha_padded, bbytes))
            }
            Some(bp) => {
                return Err(HelperError::preflight(format!(
                    "backup file does not exist: {}",
                    bp.display()
                )));
            }
            None => None,
        };

        match erase_and_program(device_path, &geom, image_path, img_bytes, &want_part) {
            Ok((blocks, pages)) => {
                println!(
                    "flashed {} bytes={} blocks={} pages={} sha256={want_part}",
                    geom.name, img_bytes, blocks, pages
                );
                Ok(())
            }
            Err(flash_err) => {
                if let Some((bp, bsha, bbytes)) = backup_info {
                    eprintln!(
                        "flash failed ({flash_err}); attempting automatic rollback from {}",
                        bp.display()
                    );
                    match erase_and_program(device_path, &geom, bp, bbytes, &bsha) {
                        Ok((blocks, pages)) => Err(HelperError::with_code(
                            EXIT_RESTORED,
                            format!(
                                "flash failed ({flash_err}); restored previous {} from backup (blocks={blocks} pages={pages} sha256={bsha})",
                                geom.name
                            ),
                        )),
                        Err(rb_err) => Err(HelperError::with_code(
                            EXIT_RESTORE_FAILED,
                            format!(
                                "flash failed ({flash_err}); AUTOMATIC ROLLBACK FAILED ({rb_err})"
                            ),
                        )),
                    }
                } else {
                    Err(HelperError::with_code(
                        EXIT_RESTORE_FAILED,
                        format!("flash failed ({flash_err}); no backup available for rollback"),
                    ))
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod linux_mtd {
    use super::*;

    pub fn check_geometry() -> Result<(), HelperError> {
        Err(HelperError::preflight(
            "check-geometry is only supported on Linux",
        ))
    }

    pub fn flash(
        _device_path: &Path,
        _image_path: &Path,
        _expected_image_sha256: &str,
        _expected_partition_sha256: &str,
        _backup_path: Option<&Path>,
    ) -> Result<(), HelperError> {
        Err(HelperError::preflight("flash is only supported on Linux"))
    }
}

fn cmd_sha256(args: &[String]) -> Result<(), HelperError> {
    let (path, limit) = match args {
        [p] => (Path::new(p), None),
        [p, len_str] => {
            let len = len_str
                .parse::<u64>()
                .map_err(|_| HelperError::preflight(format!("invalid byte count: {len_str}")))?;
            (Path::new(p), Some(len))
        }
        _ => {
            return Err(HelperError::preflight(
                "usage: una-mtd-helper sha256 <path> [bytes]",
            ));
        }
    };
    let (digest, _) = hash_file(path, limit)?;
    println!("{digest}");
    Ok(())
}

fn cmd_dump(args: &[String]) -> Result<(), HelperError> {
    let [dev_str, len_str, out_str] = args else {
        return Err(HelperError::preflight(
            "usage: una-mtd-helper dump <mtd_dev> <bytes> <out_path>",
        ));
    };
    let bytes = len_str
        .parse::<u64>()
        .map_err(|_| HelperError::preflight(format!("invalid byte count: {len_str}")))?;
    let dev_path = Path::new(dev_str);
    let out_path = Path::new(out_str);
    let mut src = File::open(dev_path)
        .map_err(|e| io::Error::new(e.kind(), format!("open {}: {e}", dev_path.display())))?;
    let mut dst = File::create(out_path)
        .map_err(|e| io::Error::new(e.kind(), format!("create {}: {e}", out_path.display())))?;
    let digest = dump_stream(&mut src, &mut dst, bytes)?;
    if dev_str.starts_with("/dev/mtd") {
        if let Ok(name) = mtd_name(dev_path) {
            check_mtd_health(name)?;
        }
    }
    println!("{digest}");
    Ok(())
}

fn run(args: &[String]) -> Result<(), HelperError> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err(HelperError::preflight(
            "usage: una-mtd-helper <check-geometry|sha256|dump|flash> ...",
        ));
    };
    match cmd.as_str() {
        "check-geometry" => {
            if !rest.is_empty() {
                return Err(HelperError::preflight(
                    "usage: una-mtd-helper check-geometry",
                ));
            }
            linux_mtd::check_geometry()
        }
        "sha256" => cmd_sha256(rest),
        "dump" => cmd_dump(rest),
        "flash" => match rest {
            [dev, img, img_sha, part_sha] => linux_mtd::flash(
                Path::new(dev),
                Path::new(img),
                img_sha,
                part_sha,
                None,
            ),
            [dev, img, img_sha, part_sha, backup] => linux_mtd::flash(
                Path::new(dev),
                Path::new(img),
                img_sha,
                part_sha,
                Some(Path::new(backup)),
            ),
            _ => Err(HelperError::preflight(
                "usage: una-mtd-helper flash <mtd_dev> <image_path> <expected_image_sha256> <expected_partition_sha256> [backup_path]",
            )),
        },
        other => Err(HelperError::preflight(format!("unknown command: {other}"))),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{}", err.message);
            ExitCode::from(err.code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Cursor,
        mem::{offset_of, size_of},
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_path(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        env::temp_dir().join(format!(
            "una-mtd-helper-test-{}-{label}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn erase_info_user_abi_layout() {
        assert_eq!(size_of::<EraseInfoUser>(), 8);
        assert_eq!(offset_of!(EraseInfoUser, start), 0);
        assert_eq!(offset_of!(EraseInfoUser, length), 4);
        assert_eq!(MEMERASE, 0x4008_4d02);
    }

    #[test]
    fn mtd_name_validation() {
        assert_eq!(mtd_name(Path::new("/dev/mtd0")).unwrap(), "mtd0");
        assert_eq!(mtd_name(Path::new("/dev/mtd1")).unwrap(), "mtd1");
        assert_eq!(mtd_name(Path::new("/dev/mtd4")).unwrap(), "mtd4");
        for bad in ["../mtd1x", "/dev/sda1", "/dev/mtd", "/dev/mtd1a", "/", ""] {
            assert!(
                mtd_name(Path::new(bad)).is_err(),
                "expected err for {bad:?}"
            );
        }
    }

    #[test]
    fn validate_sha256_hex_checks_length_and_charset() {
        let good = "A".repeat(64);
        assert_eq!(validate_sha256_hex(&good, "test").unwrap(), "a".repeat(64));
        assert!(validate_sha256_hex(&"a".repeat(63), "test").is_err());
        assert!(validate_sha256_hex(&"z".repeat(64), "test").is_err());
    }

    #[test]
    fn pads_and_skips_erased_pages() {
        let mut data = vec![0xffu8; 4]; // page 0: all 0xff, skipped
        data.extend_from_slice(&[1, 2, 3, 4]); // page 1
        data.extend_from_slice(&[9, 9]); // partial page 2
        let mut out = Vec::new();
        let n = stream_pages(&mut Cursor::new(&data), data.len() as u64, 4, |off, p| {
            out.push((off, p.to_vec()));
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 2);
        assert_eq!(out[0], (4, vec![1, 2, 3, 4]));
        assert_eq!(out[1], (8, vec![9, 9, 0xff, 0xff]));
    }

    #[test]
    fn short_image_is_error() {
        let r = stream_pages(&mut Cursor::new(vec![1u8; 3]), 8, 4, |_, _| Ok(()));
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn sha256_full_and_prefix_on_regular_file() {
        let path = temp_path("sha256");
        let payload = b"hello world 0123456789";
        fs::write(&path, payload).unwrap();

        let (full, len) = hash_file(&path, None).unwrap();
        assert_eq!(len, payload.len() as u64);
        assert_eq!(full, hex::encode(Sha256::digest(payload)));

        let (prefix, plen) = hash_file(&path, Some(5)).unwrap();
        assert_eq!(plen, 5);
        assert_eq!(prefix, hex::encode(Sha256::digest(b"hello")));

        assert_eq!(
            hash_file(&path, Some(payload.len() as u64 + 1))
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn dump_copies_exact_bytes_and_returns_sha256() {
        let src = temp_path("dump-src");
        let dst = temp_path("dump-dst");
        let payload = b"mtd1-backup-contents-extra-trailing";
        fs::write(&src, payload).unwrap();

        let mut src_f = File::open(&src).unwrap();
        let mut dst_f = File::create(&dst).unwrap();
        let digest = dump_stream(&mut src_f, &mut dst_f, 20).unwrap();
        assert_eq!(digest, hex::encode(Sha256::digest(&payload[..20])));
        assert_eq!(fs::read(&dst).unwrap(), &payload[..20]);

        let mut src_short = File::open(&src).unwrap();
        let mut sink = Vec::new();
        assert_eq!(
            dump_stream(&mut src_short, &mut sink, 100)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        let _ = fs::remove_file(&src);
        let _ = fs::remove_file(&dst);
    }

    #[test]
    fn truncated_backup_partition_hash_pads_tail_with_erased_ff_bytes() {
        let path = temp_path("trunc-backup");
        let payload = b"truncated-mtd1-backup-image";
        fs::write(&path, payload).unwrap();

        let part_size = 4096u64;
        let (padded_sha, len) = partition_hash_padded(&path, part_size).unwrap();
        assert_eq!(len, payload.len() as u64);

        let mut expected_buf = vec![0xffu8; part_size as usize];
        expected_buf[..payload.len()].copy_from_slice(payload);
        assert_eq!(padded_sha, hex::encode(Sha256::digest(&expected_buf)));

        // Exact-size backup must match plain SHA-256 without extra padding.
        let (exact_sha, exact_len) = partition_hash_padded(&path, payload.len() as u64).unwrap();
        assert_eq!(exact_len, payload.len() as u64);
        assert_eq!(exact_sha, hex::encode(Sha256::digest(payload)));

        // Oversized backup must be rejected.
        assert!(partition_hash_padded(&path, (payload.len() - 1) as u64).is_err());

        // Empty backup must be rejected.
        let empty = temp_path("empty-backup");
        fs::write(&empty, b"").unwrap();
        assert!(partition_hash_padded(&empty, part_size).is_err());

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&empty);
    }
}
