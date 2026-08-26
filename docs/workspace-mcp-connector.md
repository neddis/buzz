# IMI Workspace MCP connector

`workspace-mcp-bridge` lets a hosted Buzz agent use the IMI Workspace MCP
server without giving the agent a browser, shell, database connection, or raw
Workspace bearer token.

The path is:

```text
Buzz message -> buzz-acp -> buzz-agent -> workspace-mcp-bridge -> Workspace /api/mcp
```

The bridge converts the local stdio MCP connection expected by `buzz-agent`
into authenticated Streamable HTTP requests. It passes tool results back
without changing their JSON-RPC payloads.

## Required worker settings

Set these on the hosted worker:

```text
BUZZ_ACP_MCP_COMMAND=workspace-mcp-bridge
WORKSPACE_MCP_URL=https://<workspace-host>/api/mcp
WORKSPACE_MCP_TOKEN=<bearer token from the worker secret store>
```

Use the read-only Workspace credential during the pilot. A worker can use the
Workspace write credential later, but the remote server still filters tools by
scope and never exposes destructive postures.

Optional settings:

```text
WORKSPACE_MCP_TIMEOUT_SECS=65
WORKSPACE_MCP_ALLOW_HTTP=1
```

`WORKSPACE_MCP_ALLOW_HTTP=1` works only for loopback hosts and exists for local
tests. Production endpoints must use HTTPS.

The ACP harness forwards only the named Workspace variables to the MCP child.
It does not put them in the model prompt, and `buzz-agent` clears the child
environment before applying this explicit declaration.

## Smoke test

Start the bridge through an MCP client and verify this sequence:

1. `initialize`
2. `notifications/initialized`
3. `tools/list`
4. `tools/call` for `describeWorkspaceCapabilities`
5. `tools/call` for `listProjects`

For the Research Project Lead pilot, keep the Workspace credential read-only
until the agent's project summaries and project selection are consistently
correct. Writes remain a separate Workspace tool-contract decision.
