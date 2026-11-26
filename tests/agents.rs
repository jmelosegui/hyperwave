//! `hyperwave setup claude|copilot` edits the agents' files in place, keeps other settings and is
//! safe to run again.

use std::{fs, path::Path, process::Command};

use serde_json::{Value, json};

fn setup(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_hyperwave"))
        .arg("setup")
        .args(args)
        .env("CLAUDE_CONFIG_DIR", dir.join("claude"))
        .env("COPILOT_HOME", dir.join("copilot"))
        .env("HYPERWAVE_HOME", dir.join("home"))
        .env("HYPERWAVE_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn write(path: &Path, v: Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
}

fn commands(v: &Value) -> Vec<String> {
    let mut out = vec![];
    match v {
        Value::Array(a) => a.iter().for_each(|x| out.extend(commands(x))),
        Value::Object(o) => {
            for (k, x) in o {
                match (k.as_str(), x) {
                    ("command" | "bash", Value::String(s)) => out.push(s.clone()),
                    _ => out.extend(commands(x)),
                }
            }
        }
        _ => {}
    }
    out
}

#[test]
fn claude_setup_is_idempotent_keeps_other_settings_and_removes_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("claude");
    let servers = dir.join(".claude.json");
    let settings = dir.join("settings.json");
    write(
        &servers,
        json!({ "numStartups": 7, "mcpServers": { "other": { "command": "x" } } }),
    );
    write(
        &settings,
        json!({ "model": "opus", "hooks": { "PostToolUse": [
            { "matcher": "Bash", "hooks": [ { "type": "command", "command": "lint" } ] } ] } }),
    );

    setup(tmp.path(), &["claude"]);
    let out = setup(tmp.path(), &["claude"]);
    assert_eq!(out.matches("unchanged").count(), 3, "{out}");
    let skill = fs::read_to_string(dir.join("skills").join("hyperwave").join("SKILL.md")).unwrap();
    assert!(skill.starts_with("---\nname: hyperwave\n"), "{skill}");
    assert!(
        skill.contains("wait --client claude-code --timeout 3000"),
        "{skill}"
    );
    assert!(!skill.contains("{{"), "{skill}");

    let s = read(&servers);
    assert_eq!(s["numStartups"], 7);
    assert_eq!(s["mcpServers"]["other"]["command"], "x");
    let home = tmp.path().join("home").display().to_string();
    assert_eq!(
        s["mcpServers"]["hyperwave"]["args"],
        json!(["--home", home, "stdio", "--client", "claude-code"])
    );
    let st = read(&settings);
    assert_eq!(st["model"], "opus");
    let hooks: Vec<_> = commands(&st["hooks"])
        .into_iter()
        .filter(|c| c.contains("hyperwave"))
        .collect();
    assert_eq!(hooks.len(), 2, "{st:#}");
    assert!(
        hooks
            .iter()
            .all(|c| c.ends_with("hook --client claude-code"))
    );
    assert_eq!(st["hooks"]["PostToolUse"][0]["hooks"][0]["command"], "lint");
    assert!(dir.join("settings.json.hyperwave.bak").is_file());

    setup(tmp.path(), &["claude", "--no-hooks", "--client", "laptop"]);
    let st = read(&settings);
    assert!(st["hooks"].get("UserPromptSubmit").is_none(), "{st:#}");
    assert_eq!(
        read(&servers)["mcpServers"]["hyperwave"]["args"][4],
        "laptop"
    );

    setup(tmp.path(), &["claude", "--remove"]);
    assert_eq!(
        read(&servers),
        json!({ "numStartups": 7, "mcpServers": { "other": { "command": "x" } } })
    );
    assert_eq!(
        read(&settings),
        json!({ "model": "opus", "hooks": { "PostToolUse": [
            { "matcher": "Bash", "hooks": [ { "type": "command", "command": "lint" } ] } ] } })
    );
    assert!(!dir.join("skills").join("hyperwave").exists());
}

#[test]
fn setup_keeps_a_skill_the_owner_edited() {
    let tmp = tempfile::tempdir().unwrap();
    let skill = tmp
        .path()
        .join("copilot")
        .join("skills")
        .join("hyperwave")
        .join("SKILL.md");
    setup(tmp.path(), &["copilot", "--client", "laptop"]);
    let text = fs::read_to_string(&skill).unwrap();
    assert!(text.contains("wait --client laptop"), "{text}");

    // Unedited: a new client name refreshes it.
    setup(tmp.path(), &["copilot"]);
    assert!(
        fs::read_to_string(&skill)
            .unwrap()
            .contains("wait --client copilot ")
    );

    // Edited (marker line removed): never replaced or deleted.
    let edited: String = fs::read_to_string(&skill)
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("<!-- Written by hyperwave"))
        .map(|l| format!("{l}\n"))
        .collect::<String>()
        + "my note\n";
    fs::write(&skill, &edited).unwrap();
    let out = setup(tmp.path(), &["copilot", "--client", "other"]);
    assert!(out.contains("skill kept"), "{out}");
    setup(tmp.path(), &["copilot", "--remove"]);
    assert_eq!(fs::read_to_string(&skill).unwrap(), edited);

    // --no-skill removes an unedited skill only.
    fs::remove_file(&skill).unwrap();
    setup(tmp.path(), &["copilot"]);
    assert!(skill.is_file());
    setup(tmp.path(), &["copilot", "--no-skill"]);
    assert!(!skill.exists());
}

#[test]
fn copilot_setup_writes_server_and_hooks() {
    let tmp = tempfile::tempdir().unwrap();
    setup(tmp.path(), &["copilot"]);
    setup(tmp.path(), &["copilot"]);
    let dir = tmp.path().join("copilot");
    let server = &read(&dir.join("mcp-config.json"))["mcpServers"]["hyperwave"];
    assert_eq!(server["type"], "local");
    assert_eq!(server["args"][2], "stdio");
    assert_eq!(server["args"][4], "copilot");
    let settings = read(&dir.join("settings.json"));
    for event in ["postToolUse", "userPromptSubmitted"] {
        let list = settings["hooks"][event].as_array().unwrap();
        assert_eq!(list.len(), 1, "{settings:#}");
        assert!(
            commands(&list[0])[0].ends_with("hook --client copilot --format copilot"),
            "{settings:#}"
        );
    }

    setup(tmp.path(), &["copilot", "--remove"]);
    assert_eq!(read(&dir.join("settings.json")), json!({}));
    assert_eq!(
        read(&dir.join("mcp-config.json")),
        json!({ "mcpServers": {} })
    );
}

#[test]
fn setup_refuses_to_overwrite_invalid_json() {
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("copilot").join("settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "{ // comment\n }").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hyperwave"))
        .args(["setup", "copilot"])
        .env("COPILOT_HOME", tmp.path().join("copilot"))
        .env("HYPERWAVE_HOME", tmp.path().join("home"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not valid JSON"));
    assert_eq!(fs::read_to_string(&settings).unwrap(), "{ // comment\n }");
}
