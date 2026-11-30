# teetsh-mcp

Unofficial [MCP](https://modelcontextprotocol.io) server for [Teetsh](https://app.teetsh.com), written in Rust with the official [`rmcp`](https://github.com/modelcontextprotocol/rust-sdk/tree/main/crates/rmcp) / [`rmcp-macros`](https://github.com/modelcontextprotocol/rust-sdk/tree/main/crates/rmcp-macros) SDK. It ships as a single self-contained binary (~5 MB, no runtime needed).

Teetsh's official MCP (`mcp.teetsh.com`) is beta-only for now, so this server talks to the same API the Teetsh web app uses (`https://api.teetsh.com/v0`) with your own session.

## Install

Download the binary for your platform from the Releases page (`teetsh-mcp-aarch64-apple-darwin` for Apple Silicon Macs, `…-x86_64-pc-windows-msvc.exe` for Windows, etc.), or build it:

```bash
cargo install --path .        # or: cargo build --release
```

On macOS, a downloaded binary may need `xattr -d com.apple.quarantine teetsh-mcp` before it can run.

## Log in (once a month)

On app.teetsh.com, open the browser DevTools console (`Cmd+Option+J` / `Ctrl+Shift+J`) and run:

```js
copy(localStorage.getItem('id_token'))
```

Then save it (macOS):

```bash
mkdir -p ~/.config/teetsh-mcp && pbpaste > ~/.config/teetsh-mcp/token && chmod 600 ~/.config/teetsh-mcp/token
```

On other systems, paste it into `~/.config/teetsh-mcp/token` (Windows: `%USERPROFILE%\.config\teetsh-mcp\token`). The token lasts ~30 days and the server saves the refreshed token Teetsh sends back. If a tool says the session expired, repeat this step.

Alternative for email/password accounts: set `TEETSH_EMAIL` and `TEETSH_PASSWORD` and the server logs in by itself.

## Add to your MCP client

Claude Code:

```bash
claude mcp add --scope user teetsh -- /path/to/teetsh-mcp
```

Mistral Vibe (Vibe Desktop and the `vibe` CLI share `~/.vibe/config.toml`):

```bash
vibe mcp add teetsh --transport stdio --command /path/to/teetsh-mcp
```

Restart Vibe Desktop afterwards. The command is the safe route; editing `~/.vibe/config.toml` by hand works too (if the file already has an inline `mcp_servers = [ … ]` list, add `{ name = "teetsh", transport = "stdio", command = "/path/to/teetsh-mcp" }` to it instead):

```toml
[[mcp_servers]]
name = "teetsh"
transport = "stdio"
command = "/path/to/teetsh-mcp"
```

Optional settings go in with `--env`, e.g. `--env TEETSH_DEFAULT_CLASS=CP`. Remove it with `vibe mcp remove teetsh`.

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
| `TEETSH_TOKEN` / `TEETSH_TOKEN_FILE` | Token value, or alternative token file path. |

Séquences / fiches de prep belong to the account, not to a class, so `TEETSH_WRITE_SCHOOLS` doesn't restrict them (only `TEETSH_READ_ONLY` does). Deletions go to the Teetsh trash.

## Tools

- **Classes**: `teetsh_list_classes`, `teetsh_list_matieres`, `teetsh_class_api_path`
- **Cahier journal**: `teetsh_get_cahier_journal`, `teetsh_create_seance`, `teetsh_update_seance`, `teetsh_delete_seance`, `teetsh_set_day_status`
- **Emploi du temps**: `teetsh_get_emploi_du_temps`
- **Élèves**: `teetsh_list_eleves`, `teetsh_add_eleves`, `teetsh_update_eleve`, `teetsh_delete_eleve`
- **Séquences / fiches de prep**: `teetsh_list_sequences`, `teetsh_get_sequence`, `teetsh_get_fiche_de_prep`, `teetsh_create_sequence`, `teetsh_update_sequence`, `teetsh_create_fiche_de_prep`, `teetsh_update_fiche_de_prep`, `teetsh_delete_sequence`, `teetsh_delete_fiche_de_prep`
- **Anything else** (carnets de notes, programmations, appel, périodes, réunions…): `teetsh_api_request`

Times are local (`YYYY-MM-DDTHH:MM`). Content accepts plain text (blank line = paragraph, `- ` = bullet) or HTML.

## Development

Requires Rust 1.100.1 (pinned in `rust-toolchain.toml`).

```bash
cargo test                                          # unit tests
cargo test --test smoke -- --ignored --nocapture    # end-to-end, live API
cargo clippy --all-targets -- -D warnings
```

The end-to-end test drives the binary over MCP. It writes only to the class `TEST CLASSE` (`TEST_CLASSE=…` to change) and checks that writes to the real class (`REAL_CLASSE`, default `CP`) are refused by the guard.

Releases: push a tag `vX.Y.Z` and `.github/workflows/release.yml` builds binaries for macOS (arm64/x86_64), Linux (x86_64/arm64, static musl) and Windows, and attaches them to a GitHub release.

## Caveats

This relies on Teetsh's private web API, which can change without notice. If a tool starts failing after a Teetsh update, the endpoint shapes probably changed.
