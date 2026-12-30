use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/una-flash.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let ico_path = manifest_dir.join("assets").join("una-flash.ico");
    assert!(
        ico_path.is_file(),
        "missing Windows icon asset: {}",
        ico_path.display()
    );

    let rc_path = out_dir.join("una-flash.rc");
    let obj_path = out_dir.join("una-flash-icon.o");
    let ico_rc = ico_path.to_string_lossy().replace('\\', "/");
    fs::write(&rc_path, format!("1 ICON \"{ico_rc}\"\n")).expect("failed to write una-flash.rc");

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let candidates = ["x86_64-w64-mingw32-windres", "windres"];
    let mut ran = false;

    for tool in candidates {
        let mut cmd = Command::new(tool);
        cmd.arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&obj_path)
            .arg("-O")
            .arg("coff");
        if target_arch == "x86_64" {
            cmd.arg("--target=pe-x86-64");
        }

        match cmd.output() {
            Ok(output) => {
                if !output.status.success() {
                    panic!(
                        "{tool} failed with status {}: stdout={} stderr={}",
                        output.status,
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                ran = true;
                break;
            }
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => panic!("failed to spawn {tool}: {err}"),
        }
    }

    if !ran {
        panic!("windres (tried {candidates:?}) is required to embed assets/una-flash.ico into Windows binaries");
    }

    println!(
        "cargo:rustc-link-arg-bin=una-flash-ui={}",
        obj_path.display()
    );
}
