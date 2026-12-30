//! Collect the license notices shipped with the Cargo dependencies of the selected target.
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

fn collect(directory: &Path, nested: bool, files: &mut BTreeSet<std::path::PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if entry.file_type()?.is_file() {
            if name.starts_with("license")
                || name.starts_with("licence")
                || name.starts_with("copying")
                || name.starts_with("copyright")
                || name.starts_with("notice")
                || (nested && name.ends_with(".txt"))
            {
                files.insert(entry.path());
            }
        } else if !nested
            && entry.file_type()?.is_dir()
            && matches!(name.as_str(), "licenses" | "licences" | "fonts")
        {
            collect(&entry.path(), true, files)?;
        }
    }
    Ok(())
}

pub fn generate(root: &Path, target: &str) -> Result<String> {
    let output = Command::new("cargo")
        .current_dir(root)
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ])
        .output()?;
    ensure!(
        output.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let graph: Value = serde_json::from_slice(&output.stdout)?;
    let mut packages = BTreeMap::new();
    for package in graph["packages"].as_array().context("missing packages")? {
        packages.insert(
            package["id"].as_str().context("missing package id")?,
            package,
        );
    }
    let edges: BTreeMap<_, _> = graph["resolve"]["nodes"]
        .as_array()
        .context("missing dependency resolution")?
        .iter()
        .map(|node| (node["id"].as_str().unwrap_or_default(), &node["deps"]))
        .collect();
    let mut stack: Vec<_> = packages
        .iter()
        .filter(|(_, p)| p["name"] == "una-flash-ui" || p["name"] == "flash-cli")
        .map(|(id, _)| *id)
        .collect();
    let mut used = BTreeSet::new();
    while let Some(id) = stack.pop() {
        if used.insert(id) {
            for dep in edges[id].as_array().context("missing dependencies")? {
                if dep["dep_kinds"]
                    .as_array()
                    .context("missing dependency kinds")?
                    .iter()
                    .any(|k| k["kind"] != "dev")
                {
                    stack.push(dep["pkg"].as_str().context("missing package reference")?);
                }
            }
        }
    }
    let mut text = String::new();
    for id in used {
        let p = packages[id];
        if p["source"].is_null() {
            continue;
        }
        let path = Path::new(
            p["manifest_path"]
                .as_str()
                .context("missing manifest path")?,
        )
        .parent()
        .ok_or_else(|| anyhow!("invalid manifest"))?;
        text.push_str(&format!(
            "\n===== {} {} · {} =====\n",
            p["name"].as_str().unwrap_or_default(),
            p["version"].as_str().unwrap_or_default(),
            p["license"].as_str().unwrap_or_default()
        ));
        let mut files = BTreeSet::new();
        if let Some(name) = p["license_file"].as_str() {
            files.insert(path.join(name));
        }
        collect(path, false, &mut files)?;
        for f in files {
            if f.is_file() {
                let b = fs::read(&f)?;
                text.push_str(&format!("\n{}\n", f.strip_prefix(path)?.display()));
                text.push_str(&String::from_utf8_lossy(&b));
                text.push('\n');
            }
        }
    }
    Ok(text)
}
