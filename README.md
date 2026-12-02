# teetsh-mcp

Unofficial [MCP](https://modelcontextprotocol.io) server for [Teetsh](https://app.teetsh.com), written in Rust with the official [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk/tree/main/crates/rmcp) / [`rmcp-macros`](https://github.com/modelcontextprotocol/rust-sdk/tree/main/crates/rmcp-macros) SDK. It ships as a single self-contained binary (~5 MB, no runtime needed).

Teetsh's official MCP (`mcp.teetsh.com`) is beta-only for now, so this server talks to the same API the Teetsh web app uses (`https://api.teetsh.com/v0`) with your own session.

## Quick start (Windows, Linux, macOS)

1. **Download** the binary for your computer from the [latest release](https://github.com/Pixselve/teetsh-mcp/releases/latest) and put it somewhere permanent (e.g. `~/bin/teetsh-mcp`, or `C:\Tools\teetsh-mcp.exe` on Windows; you can rename it):

   | Computer | File |
   |---|---|
   | Windows | `teetsh-mcp-x86_64-pc-windows-msvc.exe` |
   | Linux | `teetsh-mcp-x86_64-unknown-linux-musl` (or `aarch64-…`) |

   On Linux, make it runnable first: `chmod +x teetsh-mcp`.

   **macOS**: no prebuilt binary; build it with [Rust](https://rustup.rs) instead: `cargo install --git https://github.com/Pixselve/teetsh-mcp` (the binary lands in `~/.cargo/bin/teetsh-mcp`), then continue with step 2.

2. **Log in**: open a terminal (PowerShell on Windows) in that folder and run

   ```bash
   ./teetsh-mcp login
   ```

   It asks you to run `copy(localStorage.getItem('id_token'))` in the browser console on app.teetsh.com (F12, or `Cmd+Option+J` on Mac), then paste the result. The token lasts about 30 days, and the server keeps it fresh while you use it; if a tool says the session expired, run `login` again.

3. **Add it to Mistral Vibe** (Vibe Desktop and the `vibe` CLI; no `vibe` command needed):

   ```bash
   ./teetsh-mcp install vibe
   ```

   Then restart Vibe Desktop. It writes the entry to `~/.vibe/config.toml` (Windows: `%USERPROFILE%\.vibe\config.toml`, or `$VIBE_HOME`), keeps a `config.toml.bak` backup, and points Vibe at the binary's current location, so run it again if you move the file. `./teetsh-mcp uninstall vibe` removes it.

Build from source instead: `cargo install --git https://github.com/Pixselve/teetsh-mcp`.

## Other MCP clients

Claude Code:

```bash
claude mcp add --scope user teetsh -- /path/to/teetsh-mcp
```

Mistral Vibe by hand, if you prefer the `vibe` CLI (when installed): `vibe mcp add teetsh --transport stdio --command /path/to/teetsh-mcp`.

Claude Desktop / other clients (`claude_desktop_config.json`):

```json
{ "mcpServers": { "teetsh": { "command": "/path/to/teetsh-mcp" } } }
```

## Configuration (environment variables)

| Variable | Effect |
|---|---|
| `TEETSH_WRITE_SCHOOLS="TEST CLASSE"` | Optional write guard: class writes (cahier journal, élèves, raw class paths) only allowed for these classes (names or ids, comma-separated). |
| `TEETSH_READ_ONLY=1` | Refuses every write. |
| `TEETSH_DEFAULT_CLASS="CP"` | Class used when a tool call doesn't name one. |
| `TEETSH_TIMEZONE` | Default `Europe/Paris`. |
| `TEETSH_TOKEN` / `TEETSH_TOKEN_FILE` | Token value, or alternative token file path (default `~/.config/teetsh-mcp/token`). |
| `TEETSH_EMAIL` / `TEETSH_PASSWORD` | Email/password accounts only: log in automatically instead of using a token. |

Séquences / fiches de prep belong to the account, not to a class, so `TEETSH_WRITE_SCHOOLS` doesn't restrict them (only `TEETSH_READ_ONLY` does). Deletions go to the Teetsh trash.

## Tools

- **Classes**: `teetsh_list_classes`, `teetsh_list_matieres`, `teetsh_class_api_path`
- **Cahier journal**: `teetsh_get_cahier_journal`, `teetsh_create_seance`, `teetsh_update_seance`, `teetsh_delete_seance`, `teetsh_set_day_status`
- **Emploi du temps**: `teetsh_get_emploi_du_temps`
- **Élèves**: `teetsh_list_eleves`, `teetsh_add_eleves`, `teetsh_update_eleve`, `teetsh_delete_eleve`
- **Programme officiel**: `teetsh_search_programme` (Discipline > Domaine > Sous-domaine > Objectif d'apprentissage, from the programme chosen in your Teetsh settings)
- **Séquences / fiches de prep**: `teetsh_list_sequences`, `teetsh_get_sequence`, `teetsh_get_fiche_de_prep`, `teetsh_create_sequence`, `teetsh_update_sequence`, `teetsh_create_fiche_de_prep`, `teetsh_update_fiche_de_prep`, `teetsh_delete_sequence`, `teetsh_delete_fiche_de_prep`
- **Anything else** (carnets de notes, programmations, appel, périodes, réunions…): `teetsh_api_request`

Times are local (`YYYY-MM-DDTHH:MM`).

Séances, fiches de prep and séquences take `discipline`, `domaine`, `sous_domaine` and `objectifs` (names matched ignoring case and accents, or ids; an objective that isn't in the programme is saved as a personal objective). Older items that still store these four fields as free text are edited as free text. Fiche tools work on standalone fiches too: leave out `sequence_id`. Séances and fiches also take `materiel` (a list). Each field replaces its value; `[]` clears it.

Content accepts plain text (blank line = paragraph, `- ` = bullet, `**gras**`, `*italique*`, `__souligné__`, `~~barré~~`), optionally mixed with inline HTML for colors and fonts (`<span style="color: #e03e2d">`, `background-color`, `font-size: 1.5rem`, `font-family`), or full HTML (headings, lists, tables, `text-align`).

## Development

Requires Rust 1.100.1 (pinned in `rust-toolchain.toml`).

```bash
cargo test                                          # unit tests
cargo test --test smoke -- --ignored --nocapture    # end-to-end, live API
cargo clippy --all-targets -- -D warnings
```

The end-to-end test drives the binary over MCP. It writes only to the class `TEST CLASSE` (`TEST_CLASSE=…` to change) and checks that writes to the real class (`REAL_CLASSE`, default `CP`) are refused by the guard.

Releases: push a tag `vX.Y.Z` and `.github/workflows/release.yml` builds binaries for Linux (x86_64/arm64, static musl) and Windows, and attaches them to a GitHub release.

## Caveats

This relies on Teetsh's private web API, which can change without notice. If a tool starts failing after a Teetsh update, the endpoint shapes probably changed.
