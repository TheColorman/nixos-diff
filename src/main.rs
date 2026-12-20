use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;

mod release_notes;
mod rendered_diff;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Old NixOS system path or generation link
    old: PathBuf,

    /// New NixOS system path or generation link
    new: PathBuf,

    /// Override the old system's nixpkgs commit (a full or abbreviated SHA)
    #[arg(long)]
    old_nixpkgs_rev: Option<String>,

    /// Override the new system's nixpkgs commit (a full or abbreviated SHA)
    #[arg(long)]
    new_nixpkgs_rev: Option<String>,

    /// Print the raw unified release-note diff (also the default when redirected)
    #[arg(long)]
    raw: bool,
}

#[derive(Deserialize)]
struct CommitSearch {
    total_count: usize,
    incomplete_results: bool,
    items: Vec<Commit>,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
}

#[derive(Deserialize)]
struct NixosVersion {
    #[serde(rename = "nixpkgsRevision")]
    nixpkgs_revision: String,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let old = args
        .old
        .canonicalize()
        .with_context(|| format!("could not resolve old system path {}", args.old.display()))?;
    let new = args
        .new
        .canonicalize()
        .with_context(|| format!("could not resolve new system path {}", args.new.display()))?;

    let status = Command::new("dix")
        .arg("diff")
        .args([&old, &new])
        .status()
        .context("could not run dix")?;
    ensure!(status.success(), "dix diff failed ({status})");

    let agent = ureq::Agent::config_builder()
        .user_agent(concat!("nixos-diff/", env!("CARGO_PKG_VERSION")))
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let old_rev = system_revision(&agent, &old, args.old_nixpkgs_rev.as_deref()).context(
        "could not determine the old nixpkgs revision; pass the full commit hash with --old-nixpkgs-rev",
    )?;
    let new_rev = system_revision(&agent, &new, args.new_nixpkgs_rev.as_deref()).context(
        "could not determine the new nixpkgs revision; pass the full commit hash with --new-nixpkgs-rev",
    )?;
    if old_rev == new_rev {
        return Ok(());
    }

    let old_notes = release_notes::fetch(&agent, &old_rev)?;
    let new_notes = release_notes::fetch(&agent, &new_rev)?;
    let render = !args.raw && io::stdout().is_terminal();
    let mut patches = Vec::new();
    release_notes::write(&mut patches, &old_notes, &new_notes, render)?;
    if render {
        anstream::stdout().lock().write_all(&patches)?;
    } else {
        io::stdout().lock().write_all(&patches)?;
    }
    Ok(())
}

fn system_revision(agent: &ureq::Agent, system: &Path, revision: Option<&str>) -> Result<String> {
    let version;
    let revision = match revision {
        Some(revision) => revision,
        None => {
            if let Some(revision) = embedded_revision(system) {
                return Ok(revision.to_ascii_lowercase());
            }

            let path = system.join("nixos-version");
            version = fs::read_to_string(&path)
                .with_context(|| format!("could not read {}", path.display()))?;
            version
                .trim()
                .rsplit_once('.')
                .context("nixos-version has no revision suffix")?
                .1
        }
    };

    ensure!(
        is_commit_hash(revision),
        "expected a nixpkgs commit hash, got {revision:?}"
    );
    resolve_revision(agent, revision.to_ascii_lowercase())
}

fn embedded_revision(system: &Path) -> Option<String> {
    // Read the JSON embedded in the generated nixos-version script without executing it.
    let script = fs::read_to_string(system.join("sw/bin/nixos-version")).ok()?;
    script.lines().find_map(|line| {
        let version: NixosVersion = serde_json::from_str(line).ok()?;
        (version.nixpkgs_revision.len() == 40 && is_commit_hash(&version.nixpkgs_revision))
            .then_some(version.nixpkgs_revision)
    })
}

fn is_commit_hash(revision: &str) -> bool {
    (7..=40).contains(&revision.len()) && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn resolve_revision(agent: &ureq::Agent, revision: String) -> Result<String> {
    if revision.len() == 40 {
        return Ok(revision);
    }

    let url = format!("https://api.github.com/repos/NixOS/nixpkgs/commits/{revision}");
    match agent
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(mut response) => {
            let commit: Commit = response
                .body_mut()
                .read_json()
                .context("could not read GitHub commit response")?;
            if is_expansion(&commit.sha, &revision) {
                return Ok(commit.sha);
            }
        }
        Err(ureq::Error::StatusCode(404 | 422)) => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("GitHub commit lookup failed for {revision}"));
        }
    }

    let search: CommitSearch = agent
        .get("https://api.github.com/search/commits")
        .query("q", format!("hash:{revision} repo:NixOS/nixpkgs"))
        .header("Accept", "application/vnd.github+json")
        .call()
        .with_context(|| format!("GitHub commit search failed for {revision}"))?
        .body_mut()
        .read_json()
        .context("could not read GitHub commit search response")?;

    if let [commit] = search.items.as_slice()
        && search.total_count == 1
        && !search.incomplete_results
        && is_expansion(&commit.sha, &revision)
    {
        return Ok(commit.sha.clone());
    }
    bail!("GitHub could not resolve {revision} to a unique nixpkgs commit")
}

fn is_expansion(sha: &str, prefix: &str) -> bool {
    sha.len() == 40 && sha.starts_with(prefix) && is_commit_hash(sha)
}
