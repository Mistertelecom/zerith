---
name: zerith-config
description: "Use when the user asks to change how Zerith itself works: models and routing, accounts, context/compaction, memory, learning, token saver, browser, permissions, skills, MCP servers, plugins, inventory devices or vault secrets. Reads the merged config, changes one key at a time through the zerith CLI (validated before it is written), and confirms the result."
category: zerith
tags: zerith config settings routing model accounts memory skills mcp plugins inventory secret vault configuração ajustes
---

# Configuring Zerith from a conversation

**Which `zerith` to call:** inside a Zerith chat, run the CLI as `"$ZERITH_CLI"` (Git Bash) or `& $env:ZERITH_CLI` (PowerShell): it is the CLI of the running install. A plain `zerith` on PATH may be an older copy without `config set`. Below, `zerith` means that one.

Zerith is configured by `settings.toml` (user layer: `%APPDATA%\Zerith\settings.toml` on Windows, `~/.config/zerith/` on Linux/macOS; a project can override in `<project>/.zerith/settings.toml`), the OS vault for secrets, and a few stores with their own commands. Change them **through the `zerith` CLI in `shell`**, never by editing the files by hand: the CLI validates the change and keeps secrets out of plain text.

## 1. Read before changing
- `zerith config show`: every merged key, its value and the layer it came from (`default`, `user`, `project`, `env`).
- `zerith config get <key>`: one key, e.g. `zerith config get context.comfort_tokens`.
- `zerith paths`: where the files live. `zerith doctor`: what is broken.

Tell the user the current value and the change you will make before making it.

## 2. Change one key
- `zerith config set <dotted.key> <value>`: writes the **user** layer only. The value is TOML (`120000`, `true`, `"text"`, `["a","b"]`); a bare word is a string.
- `zerith config unset <dotted.key>`: back to the default.
- Arrays by index: `accounts[2].enabled false`.
- The command refuses an unknown key, a wrong type or an index out of range, and writes nothing. Read its error, fix the key, do not retry blindly.
- Never `set` an API key or password: secrets go to the vault (section 4).

Common keys:

| Need | Key / command |
| --- | --- |
| Main model | `zerith routing main <provider:model>` (or `routing.main_model`) |
| Subagent / explore / plan / summary model | `zerith routing subagent|explore|plan|compact <model>` |
| Long chats stay fast | `context.comfort_tokens` (default 120000; `0` = off) |
| Imported chats summarized sooner | `context.imported_compact_tokens` (default 40000) |
| Pinned rule for every turn | `context.pinned_instructions "text"` |
| Run tests before finishing | `context.verify_on_stop true|false` |
| Memory paused | `zerith memory pause|resume` (or `memory.paused`) |
| Post-turn learning | `learning.enabled true|false`, `learning.model <provider:model>` |
| Token saver | `token_saver.ponytail off|lite|full|ultra`, `token_saver.caveman off|lite|full|ultra` |
| Headless browser | `browser.headless true|false` |
| Permission sandbox | `permissions.mode read-only|workspace-write|danger-full-access` |

## 3. Accounts, skills, MCP, plugins, agents
- Accounts: `zerith accounts list|add|remove|enable|disable|reset-cooldown <id>`; OAuth logins: `zerith login claude-code|codex|antigravity` (the user runs it: it opens a browser).
- Skills: `zerith skills installed`, `enable|disable <name>`, `install <dir>`, `remove <name>`. Skills from Hermes: `zerith import hermes-skills <name..>`.
- MCP: `zerith mcp list|add <name> -- <cmd..>|--url <url>|remove <name>`; a new server needs `zerith mcp approve <name> --yes` from the user.
- Plugins: `zerith plugin list|show|enable|disable <name>`; trusting one (`plugin trust`) is the user's call.
- Agents: `zerith agents list`.

## 4. Secrets and devices
- Secrets live in the OS vault: `zerith secret set <name>` reads the value from stdin, so it never lands in the shell history. **Ask the user to run it** (`! zerith secret set <name>`) or to use Ajustes › Inventário › Definir senha. Never put a password or key in a command line, a file or memory.
- `zerith secret list` shows names only.
- Network devices: `net_inventory` action `list|upsert|remove` (client, host, port, user, vendor, `jump_host`, `legacy_ssh`, `secret_ref`). The password goes to the vault entry named in `secret_ref`.

## 5. After changing
- Confirm with `zerith config get <key>` (or `show`) and tell the user the old and new value.
- A change to models, routing or context applies from the next turn; the desktop app rereads settings when a turn starts. Say so.
- Changes that need the user, and that you only propose: OAuth logins, trusting a plugin or MCP server, the permission mode of their own session, and anything that writes a secret.
