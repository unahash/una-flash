use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_embedded_mtd_helper)");
    println!("cargo:rerun-if-env-changed=UNA_MTD_HELPER_BIN");
    let Some(path) = env::var_os("UNA_MTD_HELPER_BIN") else {
        println!("cargo:warning=UNA_MTD_HELPER_BIN not set; clean UNA OS NAND flashing will require external mtd helper");
        return;
    };
    let path = PathBuf::from(path);
    if path.as_os_str().is_empty() {
        println!("cargo:warning=UNA_MTD_HELPER_BIN not set; clean UNA OS NAND flashing will require external mtd helper");
        return;
    }
    println!("cargo:rerun-if-changed={}", path.display());
    let bytes = fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "failed to read UNA_MTD_HELPER_BIN ({}): {e}",
            path.display()
        )
    });
    // Validate 32-bit little-endian ARM ELF (EI_CLASS=1, EI_DATA=1, e_machine=EM_ARM=0x28).
    assert!(
        bytes.len() >= 20
            && &bytes[0..4] == b"\x7fELF"
            && bytes[4] == 1
            && bytes[5] == 1
            && u16::from_le_bytes([bytes[18], bytes[19]]) == 0x0028,
        "UNA_MTD_HELPER_BIN ({}) is not a 32-bit little-endian ARM ELF binary",
        path.display()
    );
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    fs::write(out_dir.join("una-mtd-helper.bin"), &bytes)
        .expect("failed to copy una-mtd-helper.bin into OUT_DIR");
    println!("cargo:rustc-cfg=has_embedded_mtd_helper");
}
