//! A project and what ships inside the binary: config template, adapters.

use anyhow::{Context, Result, bail};
use orchestra_runtime::config::STATE_DIR;
use std::os::unix::process::CommandExt;
use std::path::Path;

const TEMPLATE: &str = include_str!("../../../orchestra.example.toml");
const ADAPTERS: [(&str, &str); 4] = [
    ("orca", include_str!("../../../adapters/orca/orchestra-orca.sh")),
    ("locktender", include_str!("../../../adapters/locktender/orchestra-locktender.sh")),
    ("omp", include_str!("../../../adapters/omp/orchestra-omp.sh")),
    ("host", include_str!("../../../adapters/host/orchestra-host.sh")),
];

pub fn init(project: &Path) -> Result<()> {
    let dir = project.join(STATE_DIR);
    let config = dir.join("orchestra.toml");
    if config.exists() {
        bail!("{} exists", config.display());
    }
    std::fs::create_dir_all(dir.join("tasks"))?;
    // Ignores the directory itself too: nothing to add to the project's own file.
    std::fs::write(dir.join(".gitignore"), "*\n")?;
    std::fs::write(&config, TEMPLATE)?;
    println!("created {}; edit pools, profiles and models, then `orchestra add <tasks.toml>`", config.display());
    Ok(())
}

pub fn adapter(name: &str, args: &[String]) -> Result<()> {
    let known = ADAPTERS.map(|(n, _)| n);
    let (_, script) = ADAPTERS.iter().find(|(n, _)| *n == name).with_context(|| format!("unknown adapter {name}; one of {known:?}"))?;
    // Becomes the script: its exit code is the adapter's answer.
    Err(std::process::Command::new("bash").args(["-c", script, name]).args(args).exec()).context("run bash")
}
