//! Only the Go build path runs plugin code. Packaging and inspection are static.
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use forskap_plugin::{MAX_ARTIFACT, MAX_MESSAGE};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::provider::Descriptor;

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut bytes))
        .with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        bytes.len() <= limit,
        "{} exceeds {} MiB",
        path.display(),
        limit >> 20
    );
    Ok(bytes)
}

pub(super) fn read_module(path: &Path) -> Result<Vec<u8>> {
    read(path, MAX_ARTIFACT)
}

pub(super) fn inspect(path: &Path) -> Result<Descriptor> {
    let bytes = read_module(path)?;
    Ok(Descriptor {
        descriptor: forskap_plugin::extract(&bytes)?,
        revision: forskap_plugin::digest(&bytes),
    })
}

pub(super) fn package(module: &Path, manifest: &Path, output: Option<PathBuf>) -> Result<()> {
    let data = read(manifest, MAX_MESSAGE)?;
    write(read_module(module)?, &data, output)
}

fn write(module: Vec<u8>, data: &[u8], output: Option<PathBuf>) -> Result<()> {
    let (bytes, manifest) = forskap_plugin::package(module, data)?;
    let explicit = output.is_some();
    let dest = output.unwrap_or_else(|| PathBuf::from(format!("{}.wasm", manifest.name)));
    let mut file = tempfile::NamedTempFile::new_in(dest.parent().unwrap_or(Path::new(".")))
        .with_context(|| format!("creating temporary file for {}", dest.display()))?;
    file.write_all(&bytes)?;
    if explicit {
        file.persist(&dest)
            .with_context(|| format!("saving {}", dest.display()))?;
    } else {
        file.persist_noclobber(&dest).with_context(|| {
            format!(
                "saving {} (use -o to choose or replace a file)",
                dest.display()
            )
        })?;
    }
    outln!("Built {}", dest.display())
}

async fn compile(package: &str, output: &Path, wasi: bool) -> Result<()> {
    let mut go = Command::new("go");
    go.env("CGO_ENABLED", "0");
    if wasi {
        go.env("GOOS", "wasip1").env("GOARCH", "wasm");
    } else {
        go.env_remove("GOOS").env_remove("GOARCH");
    }
    let status = go
        .args(["build", "-trimpath", "-buildvcs=false", "-o"])
        .arg(output)
        .args(["--", package])
        .kill_on_drop(true)
        .status()
        .await
        .context("running go build")?;
    let target = if wasi {
        "wasip1/wasm"
    } else {
        "native describe"
    };
    ensure!(
        status.success(),
        "go build of {package} for {target} failed ({status})"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Description {
    Result(serde_json::Value),
    Error(String),
}

async fn describe(executable: &Path) -> Result<Vec<u8>> {
    let mut child = Command::new(executable)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("starting the native Go plugin for description (build a package main with a main function)")?;
    let request =
        serde_json::json!({"protocol":forskap_plugin::PROTOCOL,"operation":"describe","input":{}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&request)?)
        .await?;
    let mut data = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(MAX_MESSAGE as u64 + 1)
        .read_to_end(&mut data)
        .await?;
    ensure!(
        data.len() <= MAX_MESSAGE,
        "plugin description exceeds 8 MiB"
    );
    let status = child.wait().await?;
    ensure!(
        status.success(),
        "native plugin description failed ({status})"
    );
    match serde_json::from_slice(&data)
        .context("invalid v0 describe reply (call plugin.Serve() from main and log to stderr)")?
    {
        Description::Result(manifest) => Ok(serde_json::to_vec(&manifest)?),
        Description::Error(message) => bail!("plugin description failed: {message}"),
    }
}

pub(super) async fn build(package: &str, output: Option<PathBuf>) -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let executable = tmp.path().join("describe");
    compile(package, &executable, false).await?;
    let data = tokio::time::timeout(Duration::from_secs(30), describe(&executable))
        .await
        .context("native plugin description timed out")??;
    let module = tmp.path().join("plugin.wasm");
    compile(package, &module, true).await?;
    write(read_module(&module)?, &data, output)
}
