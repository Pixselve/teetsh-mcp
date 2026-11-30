//! Command-line helpers so users don't need extra tools:
//!   teetsh-mcp login            paste and save the Teetsh session token
//!   teetsh-mcp install vibe     register this binary in Mistral Vibe (Desktop + CLI)
//!   teetsh-mcp uninstall vibe

use std::{
    io::{BufRead, Write},
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value, value};

use crate::client::{Teetsh, default_token_file};

const SERVER_NAME: &str = "teetsh";

pub const HELP: &str = "\
teetsh-mcp — unofficial MCP server for Teetsh

USAGE:
    teetsh-mcp                    Run the MCP server on stdio (what MCP clients launch)
    teetsh-mcp login              Paste your Teetsh session token and save it
    teetsh-mcp install vibe       Add this server to Mistral Vibe (Vibe Desktop and the vibe CLI)
    teetsh-mcp uninstall vibe     Remove it from Mistral Vibe
    teetsh-mcp --version

Get the token on app.teetsh.com: open the browser console and run
    copy(localStorage.getItem('id_token'))
";

/// Returns Some(exit code) when a CLI subcommand was handled, None to run the server.
pub async fn run_cli(args: &[String]) -> Option<i32> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match words.as_slice() {
        [] => return None,
        ["--version" | "-V"] => {
            println!("teetsh-mcp {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        ["--help" | "-h" | "help"] => {
            print!("{HELP}");
            Ok(())
        }
        ["login"] => login().await,
        ["install", "vibe"] => install_vibe(),
        ["uninstall", "vibe"] => uninstall_vibe(),
        _ => {
            eprint!("Unknown command: {}\n\n{HELP}", words.join(" "));
            return Some(2);
        }
    };
    Some(match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error: {e:#}");
            1
        }
    })
}

// ------------------------------------------------------------------ login

async fn login() -> Result<()> {
    println!(
        "On app.teetsh.com (logged in), open the browser console (F12 or Cmd+Option+J) and run:"
    );
    println!("    copy(localStorage.getItem('id_token'))");
    print!("Then paste the token here and press Enter: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let token = line
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_string();
    if token.is_empty() {
        bail!("no token pasted");
    }

    // Validate before saving.
    unsafe { std::env::set_var("TEETSH_TOKEN", &token) };
    let api = Teetsh::from_env()?;
    let user = api
        .request("GET", "/user", None)
        .await
        .context("this token was rejected by Teetsh")?;
    unsafe { std::env::remove_var("TEETSH_TOKEN") };

    let path = std::env::var("TEETSH_TOKEN_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_token_file());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, &token)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    let name = format!(
        "{} {}",
        user["givenName"].as_str().unwrap_or_default(),
        user["familyName"].as_str().unwrap_or_default()
    );
    println!(
        "Logged in as {}. Token saved to {}",
        name.trim(),
        path.display()
    );
    Ok(())
}

// ------------------------------------------------------------- Vibe config

fn vibe_config_path() -> PathBuf {
    if let Some(home) = std::env::var_os("VIBE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join("config.toml");
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".vibe").join("config.toml")
}

fn load_doc(path: &PathBuf) -> Result<DocumentMut> {
    if !path.exists() {
        return Ok(DocumentMut::new());
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    text.parse::<DocumentMut>().with_context(|| {
        format!(
            "{} is not valid TOML; fix it before installing",
            path.display()
        )
    })
}

fn save_doc(path: &PathBuf, doc: &DocumentMut) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        let backup = path.with_extension("toml.bak");
        std::fs::copy(path, &backup)
            .with_context(|| format!("backing up to {}", backup.display()))?;
    }
    std::fs::write(path, doc.to_string()).with_context(|| format!("writing {}", path.display()))
}

/// Add or replace the `teetsh` entry, whatever style `mcp_servers` is written in.
pub fn upsert_server(doc: &mut DocumentMut, command: &str) -> Result<()> {
    let is_ours = |name: Option<&str>| name == Some(SERVER_NAME);
    match doc.get_mut("mcp_servers") {
        None => {
            let mut aot = ArrayOfTables::new();
            aot.push(server_table(command));
            doc.insert("mcp_servers", Item::ArrayOfTables(aot));
        }
        Some(Item::ArrayOfTables(aot)) => {
            aot.retain(|t| !is_ours(t.get("name").and_then(|v| v.as_str())));
            aot.push(server_table(command));
        }
        Some(Item::Value(Value::Array(arr))) => {
            arr.retain(|v| {
                !is_ours(
                    v.as_inline_table()
                        .and_then(|t| t.get("name"))
                        .and_then(|v| v.as_str()),
                )
            });
            let mut t = InlineTable::new();
            t.insert("name", SERVER_NAME.into());
            t.insert("transport", "stdio".into());
            t.insert("command", command.into());
            arr.push(t);
            arr.fmt();
        }
        Some(_) => bail!("`mcp_servers` in the Vibe config has an unexpected format"),
    }
    Ok(())
}

fn server_table(command: &str) -> Table {
    let mut t = Table::new();
    t["name"] = value(SERVER_NAME);
    t["transport"] = value("stdio");
    t["command"] = value(command);
    t
}

pub fn remove_server(doc: &mut DocumentMut) -> bool {
    let is_ours = |name: Option<&str>| name == Some(SERVER_NAME);
    match doc.get_mut("mcp_servers") {
        Some(Item::ArrayOfTables(aot)) => {
            let before = aot.len();
            aot.retain(|t| !is_ours(t.get("name").and_then(|v| v.as_str())));
            before != aot.len()
        }
        Some(Item::Value(Value::Array(arr))) => {
            let before = arr.len();
            arr.retain(|v| {
                !is_ours(
                    v.as_inline_table()
                        .and_then(|t| t.get("name"))
                        .and_then(|v| v.as_str()),
                )
            });
            before != arr.len()
        }
        _ => false,
    }
}

fn install_vibe() -> Result<()> {
    let exe = std::env::current_exe().context("cannot locate this executable")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    // canonicalize() on Windows yields a \\?\ prefix that some launchers dislike.
    let command = exe
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .to_string();
    let path = vibe_config_path();
    let mut doc = load_doc(&path)?;
    upsert_server(&mut doc, &command)?;
    save_doc(&path, &doc)?;
    println!("Added MCP server `{SERVER_NAME}` to {}", path.display());
    println!("    command = {command}");
    println!("Restart Vibe Desktop (or start a new vibe session) to load it.");
    if !default_token_file().exists() && std::env::var_os("TEETSH_TOKEN_FILE").is_none() {
        println!("\nYou are not logged in yet: run `teetsh-mcp login`.");
    }
    Ok(())
}

fn uninstall_vibe() -> Result<()> {
    let path = vibe_config_path();
    let mut doc = load_doc(&path)?;
    if remove_server(&mut doc) {
        save_doc(&path, &doc)?;
        println!("Removed MCP server `{SERVER_NAME}` from {}", path.display());
    } else {
        println!("`{SERVER_NAME}` was not configured in {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(doc: &DocumentMut) -> Vec<String> {
        let v: toml::Value = toml::from_str(&doc.to_string()).unwrap();
        v["mcp_servers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn empty_config() {
        let mut d = DocumentMut::new();
        upsert_server(&mut d, r"C:\Users\me\teetsh-mcp.exe").unwrap();
        assert_eq!(names(&d), ["teetsh"]);
        let v: toml::Value = toml::from_str(&d.to_string()).unwrap();
        assert_eq!(
            v["mcp_servers"][0]["command"].as_str(),
            Some(r"C:\Users\me\teetsh-mcp.exe")
        );
    }

    #[test]
    fn inline_array_is_kept_inline() {
        let mut d: DocumentMut = "active_model = \"x\"\nmcp_servers = [\n    { name = \"other\", transport = \"http\", url = \"http://127.0.0.1:8000/mcp\" },\n]\n\n[providers]\nname = \"mistral\"\n".parse().unwrap();
        upsert_server(&mut d, "/bin/teetsh-mcp").unwrap();
        upsert_server(&mut d, "/bin/teetsh-mcp").unwrap(); // idempotent
        assert_eq!(names(&d), ["other", "teetsh"]);
        assert!(remove_server(&mut d));
        assert_eq!(names(&d), ["other"]);
    }

    #[test]
    fn array_of_tables() {
        let mut d: DocumentMut = "[[mcp_servers]]\nname = \"other\"\ntransport = \"http\"\nurl = \"http://x\"\n\n[[mcp_servers]]\nname = \"teetsh\"\ntransport = \"stdio\"\ncommand = \"/old\"\n".parse().unwrap();
        upsert_server(&mut d, "/new").unwrap();
        assert_eq!(names(&d), ["other", "teetsh"]);
        assert!(d.to_string().contains("/new") && !d.to_string().contains("/old"));
    }
}
