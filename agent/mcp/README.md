# MCP configuration

`flowN6 mcp` is an MCP server over stdio (JSON-RPC 2.0, protocol 2025-06-18) with exactly the eleven
`flown6_*` tools from `../tools/tools.json`.

| Host | File | Where to |
| --- | --- | --- |
| Claude Code | `claude-code.mcp.json` | as `.mcp.json` into the working directory, or `claude mcp add flown6 -- flowN6 mcp --image … --catalog … --staging …` |
| OpenCode | `opencode.json` | into the project directory; switches off bash/edit/write/webfetch |
| pi | `pi.md` | via the runner in `../runner/` |

Adjust the paths. `--truth` is optional (default: `truth/` next to the image). Then load the skill
`../skill/SKILL.md`.
