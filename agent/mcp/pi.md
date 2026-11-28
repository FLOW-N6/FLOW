# pi: integrating the FLOW tools

pi has no built-in MCP client; the guided mode therefore uses `agent/runner/` (connects itself
to `flowN6 mcp` and registers only its tools). For an interactive pi session:

```bash
cd agent && npm ci
# only the FLOW tools, no built-in ones (read/bash/edit/write):
FLOWN6_AGENT_BASE=pi node runner/run-step.ts < request.json
```

`request.json` follows the runner protocol from `agent/README.md`; `mcp.command`/`mcp.args` point to
`flowN6 mcp --image … --catalog … --staging …`. Whoever uses pi directly as a CLI starts it with
`--no-extensions -e <own-extension.ts> --tools flown6_run_report,flown6_inspect,…` (allowlist; the
built-in tools read/bash/edit/write are missing from it) and an extension that registers the MCP tools via
`pi.registerTool()` – `runner/pi.ts` and `runner/mcp-client.ts` are the template.
