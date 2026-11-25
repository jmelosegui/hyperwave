//! Update checks against GitHub releases and self-update through the installer scripts.

use std::{
    io::IsTerminal,
    path::Path,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::version::{REPO, VERSION, is_dev_build};

const CHECK_EVERY_SECS: u64 = 24 * 60 * 60;
const CACHE_FILE: &str = "update-check.json";

pub fn installer_url(windows: bool) -> String {
    if let Ok(url) = std::env::var("HYPERWAVE_INSTALLER_URL") {
        return url;
    }
    let file = if windows { "install.ps1" } else { "install.sh" };
    format!("https://raw.githubusercontent.com/{REPO}/main/scripts/{file}")
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    checked_at: u64,
    latest: Option<String>,
}

/// A parsed `x.y.z[-pre]` version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub parts: [u64; 3],
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('v');
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (s, None),
        };
        let mut parts = [0u64; 3];
        let mut it = core.split('.');
        for p in &mut parts {
            *p = it.next()?.parse().ok()?;
        }
        if it.next().is_some() {
            return None;
        }
        Some(Self { parts, pre })
    }

    /// True when `self` is newer than `other`. A release beats a prerelease of the same version.
    pub fn is_newer_than(&self, other: &Version) -> bool {
        match self.parts.cmp(&other.parts) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => match (&self.pre, &other.pre) {
                (None, Some(_)) => true,
                (Some(a), Some(b)) => compare_pre(a, b) == std::cmp::Ordering::Greater,
                _ => false,
            },
        }
    }
}

fn compare_pre(a: &str, b: &str) -> std::cmp::Ordering {
    let (pa, pb): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
    for (x, y) in pa.iter().zip(&pb) {
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(n), Ok(m)) => n.cmp(&m),
            _ => x.cmp(y),
        };
        if ord.is_ne() {
            return ord;
        }
    }
    pa.len().cmp(&pb.len())
}

fn http(timeout: Duration) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(timeout)
        .user_agent(format!("hyperwave/{VERSION}"))
        .build()?)
}

/// The newest release tag on GitHub (including prereleases when asked).
pub async fn latest_release(prerelease: bool, timeout: Duration) -> Result<String> {
    let api = std::env::var("HYPERWAVE_RELEASES_API")
        .unwrap_or_else(|_| format!("https://api.github.com/repos/{REPO}/releases"));
    let client = http(timeout)?;
    if !prerelease {
        let r: Release = client
            .get(format!("{api}/latest"))
            .header("accept", "application/vnd.github+json")
            .send()
            .await?
            .error_for_status()
            .context("asking GitHub for the latest release")?
            .json()
            .await?;
        return Ok(r.tag_name);
    }
    let releases: Vec<Release> = client
        .get(format!("{api}?per_page=20"))
        .header("accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()
        .context("listing GitHub releases")?
        .json()
        .await?;
    releases
        .into_iter()
        .filter(|r| !r.draft && (prerelease || !r.prerelease))
        .filter_map(|r| Version::parse(&r.tag_name).map(|v| (v, r.tag_name)))
        .reduce(|best, cur| {
            if cur.0.is_newer_than(&best.0) {
                cur
            } else {
                best
            }
        })
        .map(|(_, tag)| tag)
        .context("no releases found")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Prints a one-line notice on stderr when a newer release exists. Checks GitHub at most once a
/// day, only for interactive release builds, and never fails the command.
pub async fn notify_if_outdated(home: &Path) {
    if is_dev_build()
        || std::env::var_os("HYPERWAVE_NO_UPDATE_CHECK").is_some()
        || !std::io::stderr().is_terminal()
    {
        return;
    }
    let path = home.join(CACHE_FILE);
    let mut cache: Cache = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if now().saturating_sub(cache.checked_at) >= CHECK_EVERY_SECS {
        cache.checked_at = now();
        if let Ok(tag) = latest_release(false, Duration::from_secs(2)).await {
            cache.latest = Some(tag);
        }
        if std::fs::create_dir_all(home).is_ok() {
            let _ = std::fs::write(&path, serde_json::to_vec(&cache).unwrap_or_default());
        }
    }
    if let (Some(latest), Some(current)) = (
        cache.latest.as_deref().and_then(Version::parse),
        Version::parse(VERSION),
    ) && latest.is_newer_than(&current)
    {
        eprintln!(
            "hyperwave {} is available (you have {VERSION}). Run `hyperwave update` to install it.",
            cache.latest.unwrap_or_default().trim_start_matches('v')
        );
    }
}

/// `hyperwave update`: checks for a newer release and reinstalls through the installer script.
pub async fn run(prerelease: bool, check_only: bool, force: bool) -> Result<i32> {
    let latest = latest_release(prerelease, Duration::from_secs(15)).await?;
    let current = Version::parse(VERSION);
    let newer = match (Version::parse(&latest), &current) {
        (Some(l), Some(c)) => l.is_newer_than(c),
        _ => true,
    };
    let latest_plain = latest.trim_start_matches('v');
    if !newer && !force {
        println!("hyperwave {VERSION} is up to date (latest: {latest_plain}).");
        return Ok(0);
    }
    if check_only {
        if newer {
            println!(
                "hyperwave {latest_plain} is available (you have {VERSION}). Run `hyperwave update` to install it."
            );
        } else {
            println!("hyperwave {VERSION} is up to date (latest: {latest_plain}).");
        }
        return Ok(0);
    }
    println!("Updating hyperwave {VERSION} -> {latest_plain} ...");
    let exe = std::env::current_exe().context("finding the hyperwave executable")?;
    let dir = exe
        .parent()
        .context("finding the install folder")?
        .to_path_buf();
    let windows = cfg!(windows);
    let url = installer_url(windows);
    let mut cmd = if windows {
        let mut script = format!("& ([scriptblock]::Create((Invoke-RestMethod '{url}')))");
        if prerelease {
            script.push_str(" -Prerelease");
        }
        let mut c = Command::new("powershell");
        c.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &script,
        ]);
        // Started from PowerShell 7, Windows PowerShell would inherit 7's module path and miss
        // built-in cmdlets such as Get-FileHash; without it, it rebuilds its own default.
        c.env_remove("PSModulePath");
        c
    } else {
        let flag = if prerelease { " --prerelease" } else { "" };
        let mut c = Command::new("bash");
        c.args(["-c", &format!("curl -fsSL '{url}' | bash -s --{flag}")]);
        c
    };
    cmd.env("HYPERWAVE_INSTALL_DIR", &dir)
        .env("HYPERWAVE_VERSION_TAG", &latest);
    let status = cmd.status().context("running the installer")?;
    if !status.success() {
        bail!(
            "the installer failed ({status}). You can rerun it by hand, see https://github.com/{REPO}#install"
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn compares_versions() {
        assert!(v("v1.2.0").is_newer_than(&v("1.1.9")));
        assert!(v("1.0.0").is_newer_than(&v("1.0.0-rc.1")));
        assert!(v("1.0.0-rc.2").is_newer_than(&v("1.0.0-rc.1")));
        assert!(v("1.0.0-rc.10").is_newer_than(&v("1.0.0-rc.9")));
        assert!(!v("1.0.0").is_newer_than(&v("1.0.0")));
        assert!(!v("1.0.0-dev").is_newer_than(&v("1.0.0")));
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("garbage").is_none());
    }
}
