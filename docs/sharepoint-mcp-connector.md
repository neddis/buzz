# IMI SharePoint MCP connector

`sharepoint-mcp-bridge` lets a hosted Buzz service agent call the separately
authenticated IMI SharePoint MCP endpoint. The agent does not receive Microsoft
tokens or direct Graph credentials.

```text
Buzz message
  -> buzz-acp
  -> agent runtime
  -> sharepoint-mcp-bridge
  -> https://workspace.consultimi.com.au/api/sharepoint-mcp
  -> Microsoft Graph
```

## Worker configuration

```text
BUZZ_ACP_MCP_COMMAND=sharepoint-mcp-bridge
SHAREPOINT_MCP_URL=https://workspace.consultimi.com.au/api/sharepoint-mcp
SHAREPOINT_MCP_TOKEN=<read or write bearer token from the worker secret store>
```

The ACP process forwards only the named SharePoint connector variables to the
MCP child. It does not put them in the model prompt or the general developer
tool environment.

Production endpoints must use HTTPS. Loopback-only testing may set:

```text
SHAREPOINT_MCP_ALLOW_HTTP=1
SHAREPOINT_MCP_TIMEOUT_SECS=65
```

The read token exposes discovery, listing, search, metadata and supported file
text extraction. The write token additionally exposes folder creation, bounded
text-file writes and organization-only sharing links. Link creation requires a
direct human request recorded in the tool input. Anonymous links are not
available.

Keep the locally managed copy stopped when the same Buzz identity runs on
Fargate.

## On-demand Fargate hosting

The reusable dispatcher files are:

- `deploy/aws/on-demand-agent-dispatcher.sh`;
- `deploy/aws/workspace-buzz-agent-dispatcher@.service`;
- `deploy/aws/sharepoint-dispatcher.env.example`;
- `deploy/aws/sharepoint-task-definition.example.json`.

This follows the deployed Chief of Staff lifecycle: a small host-side process
polls mentions for the agent identity, starts one Fargate task when needed,
and the worker replays the triggering message. The worker exits after its
configured inactivity window. The dispatcher refuses to start unless the
agent secret has `status=ready`, an agent private key, and an auth tag.

The task receives three separate secret classes:

1. the Buzz identity, prompt, owner, and model-gateway settings;
2. the SharePoint MCP write token;
3. no Microsoft credential at all.

Before activation, replace every placeholder in the task definition with an
immutable image digest and exact secret ARNs. Grant the ECS execution role
`secretsmanager:GetSecretValue` only on those two secrets. Create the
CloudWatch log group, register the task definition, install the dispatcher
script and systemd template, then place the agent-specific config at:

```text
/etc/workspace-buzz-agent-dispatcher/sharepoint.env
```

Enable it only after the shared Buzz identity is approved and the local copy
of that same identity is stopped:

```text
systemctl enable --now workspace-buzz-agent-dispatcher@sharepoint.service
```

The dispatcher secret is deliberately fail-closed. Infrastructure can be
installed while its `status` is `pending`, but mention polling and task launch
do not begin until it is changed to `ready`.
