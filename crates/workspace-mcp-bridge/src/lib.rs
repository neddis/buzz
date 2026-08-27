#![forbid(unsafe_code)]

use std::time::Duration;

use anyhow::{bail, Context, Result};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use url::Url;
use zeroize::Zeroizing;

const DEFAULT_TIMEOUT_SECS: u64 = 65;
const MCP_PROTOCOL_VERSION_HEADER: &str = "MCP-Protocol-Version";

struct Config {
    endpoint: Url,
    token: Zeroizing<String>,
    timeout: Duration,
}

#[derive(Clone, Copy)]
struct BridgeEnv {
    service_name: &'static str,
    url: &'static str,
    token: &'static str,
    allow_http: &'static str,
    timeout_secs: &'static str,
}

const WORKSPACE_ENV: BridgeEnv = BridgeEnv {
    service_name: "IMI Workspace",
    url: "WORKSPACE_MCP_URL",
    token: "WORKSPACE_MCP_TOKEN",
    allow_http: "WORKSPACE_MCP_ALLOW_HTTP",
    timeout_secs: "WORKSPACE_MCP_TIMEOUT_SECS",
};

const SHAREPOINT_ENV: BridgeEnv = BridgeEnv {
    service_name: "IMI SharePoint",
    url: "SHAREPOINT_MCP_URL",
    token: "SHAREPOINT_MCP_TOKEN",
    allow_http: "SHAREPOINT_MCP_ALLOW_HTTP",
    timeout_secs: "SHAREPOINT_MCP_TIMEOUT_SECS",
};

impl Config {
    fn from_env(env: BridgeEnv) -> Result<Self> {
        let endpoint_raw = std::env::var(env.url)
            .with_context(|| format!("{} is required for the MCP bridge", env.url))?;
        let allow_http = std::env::var(env.allow_http).is_ok_and(|value| value == "1");
        let endpoint = validate_endpoint(&endpoint_raw, allow_http, env.url, env.allow_http)?;

        let token = Zeroizing::new(
            std::env::var(env.token)
                .with_context(|| format!("{} is required for the MCP bridge", env.token))?,
        );
        if token.trim().is_empty() {
            bail!("{} must not be empty", env.token);
        }

        let timeout_secs = std::env::var(env.timeout_secs)
            .ok()
            .map(|value| value.parse::<u64>())
            .transpose()
            .with_context(|| format!("{} must be an integer", env.timeout_secs))?
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(5, 300);

        Ok(Self {
            endpoint,
            token,
            timeout: Duration::from_secs(timeout_secs),
        })
    }
}

fn validate_endpoint(
    raw: &str,
    allow_http: bool,
    url_env: &str,
    allow_http_env: &str,
) -> Result<Url> {
    let endpoint = Url::parse(raw).with_context(|| format!("{url_env} must be an absolute URL"))?;
    if endpoint.username() != "" || endpoint.password().is_some() {
        bail!("{url_env} must not contain credentials");
    }
    if endpoint.fragment().is_some() {
        bail!("{url_env} must not contain a fragment");
    }

    match endpoint.scheme() {
        "https" => {}
        "http"
            if allow_http
                && endpoint
                    .host_str()
                    .is_some_and(|host| matches!(host, "127.0.0.1" | "localhost" | "::1")) => {}
        "http" => bail!(
            "{url_env} must use HTTPS; loopback HTTP is available only with {allow_http_env}=1"
        ),
        scheme => bail!("unsupported {url_env} scheme: {scheme}"),
    }
    Ok(endpoint)
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    run_with_env(WORKSPACE_ENV)
}

pub fn run_sharepoint() -> Result<(), Box<dyn std::error::Error>> {
    run_with_env(SHAREPOINT_ENV)
}

fn run_with_env(env: BridgeEnv) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(run_async(env)).map_err(Into::into)
}

async fn run_async(env: BridgeEnv) -> Result<()> {
    let config = Config::from_env(env)?;
    let client = reqwest::Client::builder()
        .timeout(config.timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .with_context(|| format!("failed to create {} HTTP client", env.service_name))?;

    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    let mut protocol_version: Option<String> = None;

    while let Some(line) = lines
        .next_line()
        .await
        .context("failed to read MCP stdin")?
    {
        if line.trim().is_empty() {
            continue;
        }

        let request: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                write_message(&mut stdout, &invalid_request_response(error.to_string())).await?;
                continue;
            }
        };

        if request.get("method").and_then(Value::as_str) == Some("initialize") {
            protocol_version = request
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }

        match forward_request(&client, &config, env, &request, protocol_version.as_deref()).await {
            Ok(messages) => {
                for message in messages {
                    write_message(&mut stdout, &message).await?;
                }
            }
            Err(error) => {
                if let Some(response) =
                    transport_error_response(&request, env.service_name, &error.to_string())
                {
                    write_message(&mut stdout, &response).await?;
                } else {
                    eprintln!("{} MCP notification failed: {error}", env.service_name);
                }
            }
        }
    }

    Ok(())
}

async fn write_message(stdout: &mut tokio::io::Stdout, message: &str) -> Result<()> {
    stdout.write_all(message.as_bytes()).await?;
    stdout.write_all(b"\n").await?;
    stdout.flush().await?;
    Ok(())
}

async fn forward_request(
    client: &reqwest::Client,
    config: &Config,
    env: BridgeEnv,
    request: &Value,
    protocol_version: Option<&str>,
) -> Result<Vec<String>> {
    let mut builder = client
        .post(config.endpoint.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json, text/event-stream")
        .header(AUTHORIZATION, format!("Bearer {}", config.token.as_str()))
        .json(request);
    if let Some(version) = protocol_version {
        builder = builder.header(MCP_PROTOCOL_VERSION_HEADER, version);
    }

    let response = builder
        .send()
        .await
        .with_context(|| format!("{} MCP endpoint could not be reached", env.service_name))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !status.is_success() {
        bail!("{} MCP endpoint returned HTTP {status}", env.service_name);
    }
    if status == reqwest::StatusCode::ACCEPTED || status == reqwest::StatusCode::NO_CONTENT {
        return Ok(Vec::new());
    }

    let body = response
        .text()
        .await
        .with_context(|| format!("failed to read {} MCP response", env.service_name))?;
    if body.trim().is_empty() {
        return Ok(Vec::new());
    }

    if content_type.contains("text/event-stream") {
        return parse_sse_messages(&body);
    }
    if content_type.contains("application/json") {
        let value: Value = serde_json::from_str(&body)
            .with_context(|| format!("{} MCP endpoint returned invalid JSON", env.service_name))?;
        return Ok(vec![serde_json::to_string(&value)?]);
    }

    bail!(
        "{} MCP endpoint returned unsupported content type",
        env.service_name
    )
}

fn parse_sse_messages(body: &str) -> Result<Vec<String>> {
    let mut messages = Vec::new();
    let mut data_lines = Vec::new();

    for line in body.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if !data_lines.is_empty() {
                let payload = data_lines.join("\n");
                data_lines.clear();
                if payload == "[DONE]" {
                    continue;
                }
                let value: Value = serde_json::from_str(&payload)
                    .context("Workspace MCP endpoint returned invalid SSE JSON")?;
                messages.push(serde_json::to_string(&value)?);
            }
            continue;
        }
        if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.strip_prefix(' ').unwrap_or(data));
        }
    }

    if messages.is_empty() {
        bail!("Workspace MCP endpoint returned an empty SSE response");
    }
    Ok(messages)
}

fn invalid_request_response(detail: String) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": Value::Null,
        "error": {
            "code": -32700,
            "message": "Invalid JSON received on MCP stdin",
            "data": detail,
        }
    })
    .to_string()
}

fn transport_error_response(request: &Value, service_name: &str, detail: &str) -> Option<String> {
    let id = request.get("id")?.clone();
    Some(
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32000,
            "message": format!("{service_name} MCP request failed"),
                "data": detail,
            }
        })
        .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_requires_https() {
        assert!(validate_endpoint(
            "https://workspace.example/api/mcp",
            false,
            "TEST_URL",
            "TEST_ALLOW_HTTP"
        )
        .is_ok());
        assert!(validate_endpoint(
            "http://workspace.example/api/mcp",
            true,
            "TEST_URL",
            "TEST_ALLOW_HTTP"
        )
        .is_err());
    }

    #[test]
    fn endpoint_allows_opt_in_loopback_http_for_tests() {
        assert!(validate_endpoint(
            "http://127.0.0.1:3000/api/mcp",
            true,
            "TEST_URL",
            "TEST_ALLOW_HTTP"
        )
        .is_ok());
        assert!(validate_endpoint(
            "http://localhost:3000/api/mcp",
            false,
            "TEST_URL",
            "TEST_ALLOW_HTTP"
        )
        .is_err());
    }

    #[test]
    fn endpoint_rejects_embedded_credentials() {
        assert!(validate_endpoint(
            "https://user:secret@workspace.example/api/mcp",
            false,
            "TEST_URL",
            "TEST_ALLOW_HTTP"
        )
        .is_err());
    }

    #[test]
    fn parses_json_from_sse_frames() {
        let messages = parse_sse_messages(
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n",
        )
        .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&messages[0]).unwrap()["id"],
            1
        );
    }

    #[test]
    fn transport_errors_preserve_request_id() {
        let request = json!({"jsonrpc":"2.0", "id":"call-7", "method":"tools/list"});
        let response = transport_error_response(&request, "IMI Workspace", "HTTP 503").unwrap();
        let value: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(value["id"], "call-7");
        assert_eq!(value["error"]["code"], -32000);
    }

    #[test]
    fn notifications_do_not_receive_synthetic_error_responses() {
        let notification = json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
        assert!(transport_error_response(&notification, "IMI Workspace", "offline").is_none());
    }
}
