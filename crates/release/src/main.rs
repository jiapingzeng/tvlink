//! Signs releases, so that tvlink can tell its own updates from anyone else's.

use std::{
    collections::{BTreeMap, BTreeSet}, env, fs, io::Write, path::{Path, PathBuf}, process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use ring::{rand::SystemRandom, signature::{Ed25519KeyPair, KeyPair}};
use serde_json::Value;
use tvlink_core::update::{MANIFEST, Release, SIGNATURE, sha256, to_hex};

const USAGE: &str = "\
tvlink-release keygen        make the signing key, once
tvlink-release sign SETUP    write latest.json and its signature next to SETUP
tvlink-release notices TARGET FILE
                             collect the licenses of the libraries in the programs

The private key is kept in .tvlink\\release.key in your home folder, or where
TVLINK_RELEASE_KEY says.";

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["keygen"] => keygen(),
        ["sign", setup] => sign(Path::new(setup)),
        ["notices", target, file] => notices(target, Path::new(file)),
        _ => bail!("{USAGE}"),
    }
}

fn key_file() -> Result<PathBuf> {
    if let Some(path) = env::var_os("TVLINK_RELEASE_KEY") {
        return Ok(path.into());
    }
    Ok(env::home_dir().context("no home folder")?.join(".tvlink").join("release.key"))
}

fn keygen() -> Result<()> {
    let path = key_file()?;
    fs::create_dir_all(path.parent().context("no folder")?)?;
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).ok().context("cannot make a key")?;
    // Losing the old key would cut every installed copy off from updates.
    let mut file = fs::File::create_new(&path).with_context(|| format!("{} already exists?", path.display()))?;
    file.write_all(key.as_ref())?;
    println!("Private key: {}\nBack it up, and never share or commit it.\n", path.display());
    println!("Put this in release/channel.toml:\nkey = \"{}\"", public(&load(&path)?));
    Ok(())
}

fn load(path: &Path) -> Result<Ed25519KeyPair> {
    let data = fs::read(path).with_context(|| format!("no signing key at {}; run keygen first", path.display()))?;
    Ed25519KeyPair::from_pkcs8(&data).ok().context("the signing key is damaged")
}

fn public(key: &Ed25519KeyPair) -> String {
    to_hex(key.public_key().as_ref())
}

fn sign(setup: &Path) -> Result<()> {
    let key = load(&key_file()?)?;
    let expected = env::var("TVLINK_UPDATE_KEY").unwrap_or_default();
    let channel = include_str!("../../../release/channel.toml");
    ensure!(
        channel.contains(&public(&key)) || expected == public(&key),
        "release/channel.toml has another public key, so installed copies would refuse this release"
    );
    let version = tvlink_core::update::VERSION.to_owned();
    let file = setup.file_name().and_then(|n| n.to_str()).context("no file name")?.to_owned();
    ensure!(file.contains(&version), "{file} is not the setup of version {version}");
    let data = fs::read(setup)?;
    let release = Release { version, file, size: data.len() as u64, sha256: sha256(&data) };
    let manifest = serde_json::to_vec_pretty(&release)?;
    fs::write(setup.with_file_name(SIGNATURE), to_hex(key.sign(&manifest).as_ref()))?;
    fs::write(setup.with_file_name(MANIFEST), manifest)?;
    println!("Signed {} {}", release.file, release.version);
    Ok(())
}

/// Writes the licenses of everything that is built into the programs for `target`.
fn notices(target: &str, file: &Path) -> Result<()> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", target])
        .output()?;
    ensure!(output.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&output.stderr));
    let all: Value = serde_json::from_slice(&output.stdout)?;
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let packages: BTreeMap<_, _> = list(&all["packages"]).into_iter().map(|p| (text(&p["id"]), p)).collect();
    let nodes: BTreeMap<_, _> = list(&all["resolve"]["nodes"]).into_iter().map(|n| (text(&n["id"]), n)).collect();

    // Only what ends up in the programs, not what builds or tests them.
    let shipped = ["tvlink-app", "tvlink-daemon", "tvlink-cli"];
    let mut waiting: Vec<_> = packages.iter().filter(|(_, p)| shipped.contains(&&*text(&p["name"]))).map(|(id, _)| id.clone()).collect();
    ensure!(waiting.len() == shipped.len(), "a program is missing from the workspace");
    let mut seen = BTreeSet::new();
    while let Some(id) = waiting.pop() {
        if seen.insert(id.clone()) {
            let built_in = |d: &Value| list(&d["dep_kinds"]).iter().any(|k| k["kind"].is_null());
            waiting.extend(list(&nodes[&id]["deps"]).iter().filter(|d| built_in(d)).map(|d| text(&d["pkg"])));
        }
    }

    // Many libraries share the same text.
    let mut texts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut names = BTreeSet::new();
    let mut without = 0;
    for package in seen.iter().map(|id| &packages[id]).filter(|p| !p["source"].is_null()) {
        let name = format!("{} {}", text(&package["name"]), text(&package["version"]));
        let license = package["license"].as_str().unwrap_or("see its license below");
        let folder = Path::new(package["manifest_path"].as_str().context("no path")?).parent().context("no folder")?.to_owned();
        let mut files: BTreeSet<_> = fs::read_dir(&folder)?.flatten().map(|f| f.path()).filter(|f| is_license(f)).collect();
        files.extend(package["license_file"].as_str().map(|f| folder.join(f)));
        ensure!(!files.is_empty() || package["license"].is_string(), "{name} has no license");
        without += usize::from(files.is_empty());
        for file in files {
            let content = String::from_utf8_lossy(&fs::read(&file)?).replace("\r\n", "\n");
            texts.entry(content.trim().to_owned()).or_default().insert(name.clone());
        }
        names.insert(format!("{name} ({license})\n  https://crates.io/crates/{}/{}", text(&package["name"]), text(&package["version"])));
    }
    let mut out = String::from("tvlink contains these libraries. Their source code is at the addresses below,\nand the licenses that came with them follow.\n\n");
    out.extend(names.iter().map(|n| format!("{n}\n")));
    for (license, users) in &texts {
        let users = users.iter().cloned().collect::<Vec<_>>().join(", ");
        out += &format!("\n{}\n{users}\n\n{license}\n", "=".repeat(80));
    }
    fs::write(file, out)?;
    println!("Wrote the licenses of {} libraries, {without} of which name one without its text", names.len());
    Ok(())
}

fn is_license(file: &Path) -> bool {
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let known = ["license", "licence", "copying", "notice", "unlicense", "copyright"];
    file.is_file() && !name.ends_with(".rs") && known.iter().any(|k| name.starts_with(k))
}
