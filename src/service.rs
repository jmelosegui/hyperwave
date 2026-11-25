//! Starting the daemon at logon: the per-user Run key on Windows, a systemd user unit on Linux and
//! a LaunchAgent on macOS. None of them need administrator rights.

use std::{path::PathBuf, process::Command};

use anyhow::{Context, Result, bail};

use crate::config::{DEFAULT_PORT, Paths, default_home};

#[cfg(target_os = "macos")]
pub const LAUNCHD_LABEL: &str = "com.jmelosegui.hyperwave";

/// Optional environment file read by the Linux and macOS services (`KEY=value` lines), because
/// those services do not inherit variables exported by your shell.
pub fn unix_env_file() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".config")
        .join("hyperwave")
        .join("env")
}

/// `--home` / `--port` when not the defaults, so another process reaches the same daemon.
pub fn global_args(paths: &Paths) -> Vec<String> {
    let mut args = Vec::new();
    if paths.home != default_home() {
        args.push("--home".into());
        args.push(paths.home.display().to_string());
    }
    if paths.port != DEFAULT_PORT {
        args.push("--port".into());
        args.push(paths.port.to_string());
    }
    args
}

/// The daemon arguments the service runs.
fn daemon_args(paths: &Paths) -> Vec<String> {
    let mut args = global_args(paths);
    args.push("daemon".into());
    args
}

fn run(cmd: &mut Command) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().to_string();
    let out = cmd.output().with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} failed: {}{}",
            String::from_utf8_lossy(&out.stderr).trim(),
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn exe() -> Result<PathBuf> {
    std::env::current_exe().context("finding the hyperwave executable")
}

/// Where the service definition lives, for messages.
pub fn location() -> String {
    #[cfg(windows)]
    {
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\hyperwave".to_string()
    }
    #[cfg(target_os = "macos")]
    {
        plist_path().display().to_string()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unit_path().display().to_string()
    }
    #[cfg(not(any(windows, unix)))]
    {
        "unsupported platform".to_string()
    }
}

#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub fn install(paths: &Paths) -> Result<()> {
    let exe = exe()?;
    let args = daemon_args(paths);
    #[cfg(windows)]
    {
        let quoted: Vec<String> = args
            .iter()
            .map(|a| {
                if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect();
        let value = format!("\"{}\" {} --detach", exe.display(), quoted.join(" "));
        run(Command::new("reg").args([
            "add",
            RUN_KEY,
            "/v",
            "hyperwave",
            "/t",
            "REG_SZ",
            "/d",
            &value,
            "/f",
        ]))?;
    }
    #[cfg(target_os = "macos")]
    {
        let plist = plist_path();
        std::fs::create_dir_all(plist.parent().unwrap())?;
        let mut cmdline = format!("exec '{}'", exe.display());
        for a in &args {
            cmdline.push_str(&format!(" '{}'", a.replace('\'', "'\\''")));
        }
        let script = format!(
            "set -a; [ -f \"$HOME/.config/hyperwave/env\" ] && . \"$HOME/.config/hyperwave/env\"; set +a; {cmdline}"
        );
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>/bin/sh</string><string>-c</string><string>{}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>StandardErrorPath</key><string>{}</string>
</dict>
</plist>
"#,
            xml_escape(&script),
            xml_escape(&paths.home.join("launchd.log").display().to_string())
        );
        std::fs::write(&plist, content)?;
        let domain = format!("gui/{}", uid()?);
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("{domain}/{LAUNCHD_LABEL}")])
            .output();
        run(Command::new("launchctl").args(["bootstrap", &domain, &plist.display().to_string()]))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let unit = unit_path();
        std::fs::create_dir_all(unit.parent().unwrap())?;
        let mut exec = format!("\"{}\"", exe.display());
        for a in &args {
            exec.push_str(&format!(" \"{a}\""));
        }
        let content = format!(
            "[Unit]\nDescription=hyperwave daemon (relays your messages to your AI agents)\nAfter=network-online.target\n\n\
             [Service]\nEnvironmentFile=-%h/.config/hyperwave/env\nExecStart={exec}\nRestart=on-failure\nRestartSec=5\n\n\
             [Install]\nWantedBy=default.target\n"
        );
        std::fs::write(&unit, content)?;
        run(Command::new("systemctl").args(["--user", "daemon-reload"]))
            .context("systemd user services are needed for `service install` on Linux")?;
        run(Command::new("systemctl").args(["--user", "enable", "hyperwave.service"]))?;
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (exe, args);
        bail!("starting at logon is not supported on this platform");
    }
    Ok(())
}

pub fn uninstall() -> Result<()> {
    #[cfg(windows)]
    {
        if is_installed() {
            run(Command::new("reg").args(["delete", RUN_KEY, "/v", "hyperwave", "/f"]))?;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let domain = format!("gui/{}", uid()?);
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("{domain}/{LAUNCHD_LABEL}")])
            .output();
        let _ = std::fs::remove_file(plist_path());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "hyperwave.service"])
            .output();
        let _ = std::fs::remove_file(unit_path());
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
    }
    Ok(())
}

pub fn is_installed() -> bool {
    #[cfg(windows)]
    {
        Command::new("reg")
            .args(["query", RUN_KEY, "/v", "hyperwave"])
            .output()
            .is_ok_and(|o| o.status.success())
    }
    #[cfg(target_os = "macos")]
    {
        plist_path().exists()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unit_path().exists()
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

#[cfg(target_os = "macos")]
fn plist_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

#[cfg(target_os = "macos")]
fn uid() -> Result<String> {
    Ok(run(Command::new("id").arg("-u"))?.trim().to_string())
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn unit_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config"))
        .join("systemd/user/hyperwave.service")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_need_no_flags() {
        let paths = Paths::new(None, None);
        assert_eq!(daemon_args(&paths), vec!["daemon"]);
        let custom = Paths::new(Some(PathBuf::from("/tmp/hw")), Some(9000));
        assert_eq!(
            daemon_args(&custom),
            vec![
                "--home",
                &PathBuf::from("/tmp/hw").display().to_string(),
                "--port",
                "9000",
                "daemon"
            ]
        );
    }
}
