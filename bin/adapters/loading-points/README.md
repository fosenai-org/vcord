# Loading-point adapters (data, not code)

Each file describes a compatible Agent host's configuration locations. The
installer (`bin/cord-plg`, `bin/lib/*.sh`) applies supported formats when
`home_dir` already exists under `$HOME`. Instructions, hooks, MCP and sandbox
grants are independent: declare only the components the host supports.

```json
{
  "kind": "cord-plg-loading-point",
  "name": "<host name, informational>",
  "home_dir": "<dir under $HOME that must already exist; never created>",
  "instruction_file": "<optional path under $HOME; managed block is appended>",
  "hook": {                       // optional: host-specific automatic events
    "file": "<path under $HOME>",
    "format": "json-hooks | toml-hooks",
    "root_key": "hooks",          // json-hooks only: object key holding event lists
    "supported_events": ["SessionStart", "PostToolUse", "Stop", "PreCompact"],
    "activation": "Review and enable these hooks in the host."
  },
  "mcp": {                        // optional: stdio registration, independent of hooks
    "file": "<host config under $HOME>",
    "format": "json-mcp-servers | toml-mcp-servers",
    "server": "cord-memory",
    "root_key": "mcpServers",     // json-mcp-servers only
    "table": "mcp_servers"        // toml-mcp-servers only
  },
  "sandbox": {                    // optional: write grant for hosts that sandbox agent commands
    "file": "<host config under $HOME>",
    "format": "toml-permission-profile",
    "profile": "cord-plg",        // profile name written and selected as default_permissions
    "grant_dirs": ["workspace-checkpoints"],   // prefix-relative dirs granted write
    "base": {":root": "read", ":tmpdir": "write", ":slash_tmp": "write"},  // mirrors host default
    "workspace_roots": {".": "write"}
  }
}
```

Writing a projection into a declared loading point is not host discovery
and not a host launch: no executable is searched for or started.

For an MCP-only descriptor, omit `instruction_file`, `hook` and `sandbox`.
The registry entry launches the installed `cord-plg mcp` over stdio. It does
not enable automatic start, stop or compaction events. These require the
host's supported event integration; MCP calls retain the native rules.

Install and doctor report `<name>-instruction`, `<name>-hook`, `<name>-mcp`
and `<name>-sandbox` separately (`mcp` and `sandbox` only when declared).
The existing `<name>` row summarizes instructions and hooks, not MCP
readiness. Omitted components are `not_applicable`; rejected components are
`failed`. A hook failure does not skip independent MCP registration. When
both use an invalid shared file, both fail without replacing user content.

The existing `loading-points.json` tracks successful ownership separately
from the latest attempt. Reinstallation retries failed components, and
uninstall can remove an older owned entry even after a later attempt fails.
Old records remain readable. Configuration success still requires an actual
host connection before claiming the integration works.
