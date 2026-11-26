//! `hyperwave setup claude|copilot`: adds (or removes) hyperwave in an agent's own configuration.
//!
//! Edits are idempotent: hyperwave's entries are replaced, everything else in the files is kept in
//! its original order. A file that is not valid JSON is never overwritten.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Map, Value, json};

/// Name of hyperwave's MCP server in the agents' configuration.
pub const SERVER: &str = "hyperwave";
const HOOK_TIMEOUT_SECS: u64 = 10;

const SKILL_TEMPLATE: &str = include_str!("../assets/SKILL.md");
/// While this line is in the installed skill, setup may replace or remove the file; an owner who
/// edits the skill deletes it to keep their version.
const SKILL_MARKER: &str = "Written by hyperwave setup, which updates this file while this line \
is here. Delete this line to keep your own edits.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Copilot,
}

impl Agent {
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Copilot => "GitHub Copilot CLI",
        }
    }

    pub fn default_client(self) -> &'static str {
        match self {
            Agent::Claude => "claude-code",
            Agent::Copilot => "copilot",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub client: String,
    pub hooks: bool,
    /// Install the agent skill (SKILL.md) that teaches the agent how to talk with the owner.
    pub skill: bool,
    pub remove: bool,
    /// `--home` / `--port` to pass on, so the agent reaches the same daemon.
    pub global: Vec<String>,
}

impl Options {
    fn args(&self, rest: &[&str]) -> Vec<String> {
        let mut v = self.global.clone();
        v.extend(rest.iter().map(|s| s.to_string()));
        v
    }
}

/// What was done to one file, for the report.
#[derive(Debug)]
pub struct Change {
    pub path: PathBuf,
    pub what: String,
    pub changed: bool,
}

/// How the agent should start hyperwave: the bare name when the `hyperwave` on PATH is this
/// executable, otherwise its absolute path.
#[derive(Debug, Clone)]
pub struct Exe {
    pub path: String,
    pub bare: bool,
}

impl Exe {
    pub fn current() -> Result<Self> {
        let exe = std::env::current_exe().context("cannot find the hyperwave executable")?;
        let exe = exe.canonicalize().unwrap_or(exe);
        let on_path = std::env::var_os("PATH")
            .map(|p| {
                std::env::split_paths(&p)
                    .map(|d| d.join(format!("hyperwave{}", std::env::consts::EXE_SUFFIX)))
                    .find(|c| c.is_file())
            })
            .unwrap_or_default();
        let bare = on_path
            .and_then(|c| c.canonicalize().ok())
            .is_some_and(|c| c == exe);
        let path = if bare {
            SERVER.to_string()
        } else {
            plain_path(&exe)
        };
        Ok(Self { path, bare })
    }

    /// The command line for a hook, for a POSIX shell or cmd.
    fn shell(&self, args: &[String]) -> String {
        let exe = if self.bare {
            SERVER.to_string()
        } else {
            format!("\"{}\"", self.path.replace('\\', "/"))
        };
        let args = args.iter().map(|a| {
            if a.chars()
                .any(|c| c.is_whitespace() || "\"'$`&|;<>()".contains(c))
            {
                format!("\"{}\"", a.replace('\\', "/"))
            } else {
                a.clone()
            }
        });
        std::iter::once(exe)
            .chain(args)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The command line for a hook run by PowerShell.
    fn powershell(&self, args: &[String]) -> String {
        let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let exe = if self.bare {
            SERVER.to_string()
        } else {
            format!("& {}", q(&self.path))
        };
        let args = args.iter().map(|a| {
            if a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./:\\".contains(c))
            {
                a.clone()
            } else {
                q(a)
            }
        });
        std::iter::once(exe)
            .chain(args)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Removes the `\\?\` prefix `canonicalize` adds on Windows.
fn plain_path(p: &Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

pub fn apply(agent: Agent, exe: &Exe, opts: &Options) -> Result<Vec<Change>> {
    match agent {
        Agent::Claude => claude(exe, opts),
        Agent::Copilot => copilot(exe, opts),
    }
}

fn home() -> Result<PathBuf> {
    dirs::home_dir().context("cannot find your home folder")
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Claude Code keeps user MCP servers in `~/.claude.json`, hooks in `~/.claude/settings.json` and
/// skills in `~/.claude/skills`; all move to `$CLAUDE_CONFIG_DIR` when it is set.
fn claude(exe: &Exe, opts: &Options) -> Result<Vec<Change>> {
    let (servers_file, config_dir) = match env_dir("CLAUDE_CONFIG_DIR") {
        Some(dir) => (dir.join(".claude.json"), dir),
        None => {
            let home = home()?;
            (home.join(".claude.json"), home.join(".claude"))
        }
    };
    let settings_file = config_dir.join("settings.json");
    let server = json!({
        "type": "stdio",
        "command": exe.path,
        "args": opts.args(&["stdio", "--client", &opts.client]),
        "env": {},
    });
    let hook_cmd = exe.shell(&opts.args(&["hook", "--client", &opts.client]));
    let hook = json!({ "type": "command", "command": hook_cmd, "timeout": HOOK_TIMEOUT_SECS });
    let events = [
        ("PostToolUse", json!({ "matcher": "*", "hooks": [hook] })),
        ("UserPromptSubmit", json!({ "hooks": [hook] })),
    ];

    let mut changes = vec![edit_servers(&servers_file, server, opts.remove)?];
    changes.push(edit_json(&settings_file, |root| {
        let removed = remove_hooks(root, |group| {
            let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return false;
            };
            hooks.retain(|h| !is_our_hook(h));
            hooks.is_empty()
        });
        if opts.remove || !opts.hooks {
            return Ok(removal_note(removed));
        }
        add_hooks(root, &events)?;
        Ok(format!(
            "hooks {} for client {}",
            names(&events),
            opts.client
        ))
    })?);
    changes.push(edit_skill(&config_dir, exe, opts)?);
    Ok(changes)
}

/// Copilot CLI keeps user MCP servers in `$COPILOT_HOME/mcp-config.json`, hooks in
/// `$COPILOT_HOME/settings.json` and skills in `$COPILOT_HOME/skills` (default `~/.copilot`).
fn copilot(exe: &Exe, opts: &Options) -> Result<Vec<Change>> {
    let dir = match env_dir("COPILOT_HOME") {
        Some(dir) => dir,
        None => home()?.join(".copilot"),
    };
    let server = json!({
        "type": "local",
        "command": exe.path,
        "args": opts.args(&["stdio", "--client", &opts.client]),
        "tools": ["*"],
    });
    let args = opts.args(&["hook", "--client", &opts.client, "--format", "copilot"]);
    let hook = if exe.bare {
        json!({ "type": "command", "command": exe.shell(&args), "timeoutSec": HOOK_TIMEOUT_SECS })
    } else {
        json!({
            "type": "command",
            "bash": exe.shell(&args),
            "powershell": exe.powershell(&args),
            "timeoutSec": HOOK_TIMEOUT_SECS,
        })
    };
    let events = [("postToolUse", hook.clone()), ("userPromptSubmitted", hook)];

    let mut changes = vec![edit_servers(
        &dir.join("mcp-config.json"),
        server,
        opts.remove,
    )?];
    changes.push(edit_json(&dir.join("settings.json"), |root| {
        let removed = remove_hooks(root, |e| is_our_hook(e));
        if opts.remove || !opts.hooks {
            return Ok(removal_note(removed));
        }
        add_hooks(root, &events)?;
        Ok(format!(
            "hooks {} for client {}",
            names(&events),
            opts.client
        ))
    })?);
    changes.push(edit_skill(&dir, exe, opts)?);
    Ok(changes)
}

/// The skill text for this agent: the template with the listener command for its client name.
fn render_skill(exe: &Exe, opts: &Options) -> String {
    let args = opts.args(&["wait", "--client", &opts.client, "--timeout", "3000"]);
    let wait = if exe.bare {
        format!("   ```\n   {}\n   ```", exe.shell(&args))
    } else {
        format!(
            "   In bash or zsh:\n\n   ```bash\n   {}\n   ```\n\n   In PowerShell:\n\n   ```powershell\n   {}\n   ```",
            exe.shell(&args),
            exe.powershell(&args)
        )
    };
    SKILL_TEMPLATE
        .replace("\r\n", "\n")
        .replace("{{MARKER}}", SKILL_MARKER)
        .replace("{{WAIT}}", &wait)
}

/// Writes (or removes) `<dir>/skills/hyperwave/SKILL.md`. A skill the owner edited (the marker
/// line is gone) is never replaced or deleted.
fn edit_skill(dir: &Path, exe: &Exe, opts: &Options) -> Result<Change> {
    let folder = dir.join("skills").join(SERVER);
    let path = folder.join("SKILL.md");
    let existing = match fs::read_to_string(&path) {
        Ok(s) => Some(s.replace("\r\n", "\n")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let ours = existing.as_deref().is_none_or(|s| s.contains(SKILL_MARKER));
    let change = |what: &str, changed: bool| Change {
        path: path.clone(),
        what: what.to_string(),
        changed,
    };
    if opts.remove || !opts.skill {
        return Ok(match existing {
            None => change("no hyperwave skill", false),
            Some(_) if !ours => change("skill kept: you edited it", false),
            Some(_) => {
                fs::remove_file(&path)
                    .with_context(|| format!("cannot remove {}", path.display()))?;
                let _ = fs::remove_dir(&folder);
                change("removed skill hyperwave", true)
            }
        });
    }
    let text = render_skill(exe, opts);
    if existing.as_deref() == Some(text.as_str()) {
        return Ok(change("skill hyperwave", false));
    }
    if !ours {
        return Ok(change(
            "skill kept: you edited it (delete it to get the current one)",
            false,
        ));
    }
    fs::create_dir_all(&folder).with_context(|| format!("cannot create {}", folder.display()))?;
    let tmp = sibling(&path, ".hyperwave.tmp");
    fs::write(&tmp, &text).with_context(|| format!("cannot write {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(change("skill hyperwave", true))
}

fn names(events: &[(&str, Value)]) -> String {
    events
        .iter()
        .map(|(e, _)| *e)
        .collect::<Vec<_>>()
        .join(", ")
}

fn removal_note(removed: usize) -> String {
    if removed == 0 {
        "no hyperwave hooks".to_string()
    } else {
        format!("removed {removed} hyperwave hook(s)")
    }
}

fn edit_servers(path: &Path, server: Value, remove: bool) -> Result<Change> {
    edit_json(path, |root| {
        if remove {
            let removed = root
                .get_mut("mcpServers")
                .and_then(Value::as_object_mut)
                .is_some_and(|m| m.remove(SERVER).is_some());
            return Ok(if removed {
                "removed MCP server hyperwave".to_string()
            } else {
                "no MCP server hyperwave".to_string()
            });
        }
        let servers = object_entry(root, "mcpServers")?;
        servers.insert(SERVER.to_string(), server);
        Ok("MCP server hyperwave".to_string())
    })
}

/// Returns `root[key]` as an object, creating it when missing.
fn object_entry<'a>(
    root: &'a mut Map<String, Value>,
    key: &str,
) -> Result<&'a mut Map<String, Value>> {
    let v = root
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    match v {
        Value::Object(m) => Ok(m),
        _ => bail!("\"{key}\" is not a JSON object"),
    }
}

/// Applies `remove_entry` to every entry of every event under `hooks`; an entry for which it
/// returns true is dropped, as are events and a `hooks` object left empty by the removal.
/// Returns how many hyperwave hooks were removed.
fn remove_hooks(
    root: &mut Map<String, Value>,
    mut remove_entry: impl FnMut(&mut Value) -> bool,
) -> usize {
    let Some(Value::Object(hooks)) = root.get_mut("hooks") else {
        return 0;
    };
    let before = count_our_hooks(hooks);
    let mut dropped = false;
    hooks.retain(|_, entries| {
        let Value::Array(list) = entries else {
            return true;
        };
        let len = list.len();
        list.retain_mut(|e| !remove_entry(e));
        dropped |= list.len() < len;
        !(list.is_empty() && len > 0)
    });
    let removed = before - count_our_hooks(hooks);
    if dropped && hooks.is_empty() {
        root.remove("hooks");
    }
    removed
}

fn count_our_hooks(hooks: &Map<String, Value>) -> usize {
    fn walk(v: &Value) -> usize {
        match v {
            Value::Array(a) => a.iter().map(walk).sum(),
            Value::Object(o) => usize::from(is_our_hook(v)) + o.get("hooks").map_or(0, walk),
            _ => 0,
        }
    }
    hooks.values().map(walk).sum()
}

fn add_hooks(root: &mut Map<String, Value>, events: &[(&str, Value)]) -> Result<()> {
    let hooks = object_entry(root, "hooks")?;
    for (event, entry) in events {
        let list = hooks
            .entry(event.to_string())
            .or_insert_with(|| Value::Array(vec![]));
        let Value::Array(list) = list else {
            bail!("\"hooks.{event}\" is not a JSON array");
        };
        list.push(entry.clone());
    }
    Ok(())
}

static OUR_HOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)hyperwave(\.exe)?['"]?(\s+--(home|port)(\s+|=)('[^']*'|"[^"]*"|\S+))*\s+hook(\s|$)"#,
    )
    .expect("valid regex")
});

fn is_our_hook(entry: &Value) -> bool {
    ["command", "bash", "powershell"]
        .iter()
        .filter_map(|k| entry.get(*k).and_then(Value::as_str))
        .any(|c| OUR_HOOK.is_match(c))
}

/// Loads a JSON object file (missing or empty means `{}`), lets `f` change it and writes it back
/// only when something changed, atomically, keeping a `.hyperwave.bak` copy of the old file.
fn edit_json(
    path: &Path,
    f: impl FnOnce(&mut Map<String, Value>) -> Result<String>,
) -> Result<Change> {
    let original = match fs::read_to_string(path) {
        Ok(s) => Some(s),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let text = original
        .as_deref()
        .unwrap_or("")
        .trim_start_matches('\u{feff}');
    let parsed: Value = if text.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str(text).with_context(|| {
            format!(
                "{} is not valid JSON (comments are not supported); fix it or edit it by hand",
                path.display()
            )
        })?
    };
    let Value::Object(mut root) = parsed else {
        bail!("{} does not hold a JSON object", path.display());
    };
    let before = Value::Object(root.clone());
    let what = f(&mut root).with_context(|| format!("cannot update {}", path.display()))?;
    let after = Value::Object(root);
    let changed = after != before;
    if changed {
        write_atomic(path, original.as_deref(), &after)?;
    }
    Ok(Change {
        path: path.to_path_buf(),
        what,
        changed,
    })
}

fn write_atomic(path: &Path, original: Option<&str>, value: &Value) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    if let Some(original) = original {
        let bak = sibling(path, ".hyperwave.bak");
        fs::write(&bak, original).with_context(|| format!("cannot write {}", bak.display()))?;
    }
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    let tmp = sibling(path, ".hyperwave.tmp");
    fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_hyperwave_hooks_only() {
        for c in [
            "hyperwave hook --client x",
            "\"C:/bin/hyperwave.exe\" hook --client x",
            "& 'C:\\bin\\hyperwave.exe' hook --format copilot",
            "/usr/local/bin/hyperwave hook",
            "hyperwave --home \"C:/My Data/hw\" --port 9000 hook --client x",
            "& 'C:\\bin\\hyperwave.exe' --home 'C:\\a b' hook",
        ] {
            assert!(is_our_hook(&json!({ "command": c })), "{c}");
        }
        for c in [
            "hyperwave-notify hook",
            "echo hyperwave",
            "hyperwave hooked",
            "my-hook",
        ] {
            assert!(!is_our_hook(&json!({ "command": c })), "{c}");
        }
    }

    #[test]
    fn hook_commands_quote_paths_for_each_shell() {
        let exe = Exe {
            path: r"C:\Program Files\hyperwave\hyperwave.exe".into(),
            bare: false,
        };
        let args: Vec<String> = ["--home", r"C:\My Data\hw", "hook"]
            .map(String::from)
            .to_vec();
        let sh = exe.shell(&args);
        let ps = exe.powershell(&args);
        assert_eq!(
            sh,
            r#""C:/Program Files/hyperwave/hyperwave.exe" --home "C:/My Data/hw" hook"#
        );
        assert_eq!(
            ps,
            r"& 'C:\Program Files\hyperwave\hyperwave.exe' --home 'C:\My Data\hw' hook"
        );
        assert!(is_our_hook(&json!({ "bash": sh })));
        assert!(is_our_hook(&json!({ "powershell": ps })));
    }

    #[test]
    fn removing_keeps_other_hooks_and_drops_empty_groups() {
        let mut root = json!({ "hooks": {
            "PostToolUse": [
                { "matcher": "*", "hooks": [ { "type": "command", "command": "hyperwave hook" } ] },
                { "matcher": "Bash", "hooks": [ { "type": "command", "command": "lint" },
                                                 { "type": "command", "command": "hyperwave hook" } ] }
            ],
            "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "hyperwave hook" } ] } ],
            "Stop": []
        }})
        .as_object()
        .unwrap()
        .clone();
        let removed = remove_hooks(&mut root, |g| {
            let hooks = g["hooks"].as_array_mut().unwrap();
            hooks.retain(|h| !is_our_hook(h));
            hooks.is_empty()
        });
        assert_eq!(removed, 3);
        assert_eq!(
            Value::Object(root),
            json!({ "hooks": {
                "PostToolUse": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": "lint" } ] } ],
                "Stop": []
            }})
        );
    }
}
