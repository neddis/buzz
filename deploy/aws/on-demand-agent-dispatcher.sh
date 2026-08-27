#!/usr/bin/env bash
set -euo pipefail

INSTANCE="${1:-}"
if [[ ! "$INSTANCE" =~ ^[a-z0-9][a-z0-9_-]*$ ]]; then
  echo "usage: $0 <instance-name>" >&2
  exit 64
fi

CONFIG_FILE="/etc/workspace-buzz-agent-dispatcher/${INSTANCE}.env"
if [[ ! -r "$CONFIG_FILE" ]]; then
  echo "dispatcher config is not readable: $CONFIG_FILE" >&2
  exit 78
fi

# shellcheck disable=SC1090
source "$CONFIG_FILE"

: "${AWS_REGION:?AWS_REGION is required}"
: "${ECS_CLUSTER:?ECS_CLUSTER is required}"
: "${TASK_FAMILY:?TASK_FAMILY is required}"
: "${AGENT_SECRET_ID:?AGENT_SECRET_ID is required}"
: "${IMAGE:?IMAGE is required}"
: "${NETWORK_CONFIG:?NETWORK_CONFIG is required}"

RELAY_URL="${RELAY_URL:-wss://workspace-buzz.imi.fyi}"
POLL_INTERVAL_SECONDS="${POLL_INTERVAL_SECONDS:-5}"
POLL_CONTAINER="workspace-buzz-${INSTANCE}-wake"
STATE_DIR="/var/lib/workspace-buzz-agent-dispatcher/${INSTANCE}"
ENV_FILE="/run/workspace-buzz-${INSTANCE}-dispatcher.env"
LAST_TS_FILE="$STATE_DIR/last-created-at"
SEEN_FILE="$STATE_DIR/seen-event-ids"

log() {
  printf '%s [%s] %s\n' "$(date --iso-8601=seconds)" "$INSTANCE" "$*"
}

cleanup() {
  docker rm -f "$POLL_CONTAINER" >/dev/null 2>&1 || true
  rm -f "$ENV_FILE"
}

render_env() {
  local secret_json status private_key auth_tag temp_file
  secret_json="$(aws secretsmanager get-secret-value \
    --region "$AWS_REGION" \
    --secret-id "$AGENT_SECRET_ID" \
    --query SecretString \
    --output text)"
  status="$(jq -r '.status // empty' <<<"$secret_json")"
  private_key="$(jq -r '.agent_private_key // empty' <<<"$secret_json")"
  auth_tag="$(jq -r '.auth_tag // empty' <<<"$secret_json")"

  if [[ "$status" != "ready" || -z "$private_key" || -z "$auth_tag" ]]; then
    log "wake identity is incomplete"
    return 1
  fi

  umask 077
  temp_file="$(mktemp "/run/workspace-buzz-${INSTANCE}-dispatcher.env.XXXXXX")"
  {
    printf 'BUZZ_RELAY_URL=%s\n' "$RELAY_URL"
    printf 'BUZZ_PRIVATE_KEY=%s\n' "$private_key"
    printf 'BUZZ_AUTH_TAG=%s\n' "$auth_tag"
  } >"$temp_file"
  mv -f "$temp_file" "$ENV_FILE"
  chmod 0600 "$ENV_FILE"
  unset secret_json private_key auth_tag
}

start_poll_container() {
  docker rm -f "$POLL_CONTAINER" >/dev/null 2>&1 || true
  docker run -d \
    --name "$POLL_CONTAINER" \
    --label "app=workspace-buzz-agent-dispatcher" \
    --label "agent=$INSTANCE" \
    --env-file "$ENV_FILE" \
    --read-only \
    --cap-drop ALL \
    --security-opt no-new-privileges \
    --pids-limit 32 \
    --memory 64m \
    --cpus 0.10 \
    --entrypoint sh \
    "$IMAGE" \
    -c 'exec sleep infinity' >/dev/null
}

task_is_active() {
  local status first
  for status in PENDING RUNNING; do
    first="$(aws ecs list-tasks \
      --region "$AWS_REGION" \
      --cluster "$ECS_CLUSTER" \
      --family "$TASK_FAMILY" \
      --desired-status "$status" \
      --query 'taskArns[0]' \
      --output text)"
    if [[ -n "$first" && "$first" != "None" ]]; then
      return 0
    fi
  done
  return 1
}

launch_task() {
  local result failure_count task_arn
  result="$(aws ecs run-task \
    --region "$AWS_REGION" \
    --cluster "$ECS_CLUSTER" \
    --launch-type FARGATE \
    --platform-version LATEST \
    --task-definition "$TASK_FAMILY" \
    --count 1 \
    --started-by "buzz-${INSTANCE}-dispatcher" \
    --propagate-tags TASK_DEFINITION \
    --network-configuration "$NETWORK_CONFIG")"
  failure_count="$(jq '.failures | length' <<<"$result")"
  if [[ "$failure_count" != "0" ]]; then
    jq -c '{failures}' <<<"$result" >&2
    return 1
  fi
  task_arn="$(jq -r '.tasks[0].taskArn // empty' <<<"$result")"
  if [[ -z "$task_arn" ]]; then
    log "ECS RunTask returned no task ARN"
    return 1
  fi
  log "launched $task_arn"
}

poll_mentions() {
  local since
  since="$(<"$LAST_TS_FILE")"
  since="$(( since > 0 ? since - 1 : 0 ))"
  docker exec "$POLL_CONTAINER" buzz feed get \
    --since "$since" \
    --limit 100 \
    --types mentions
}

process_mentions() {
  local feed max_ts id created_at
  feed="$1"
  jq -e 'type == "array"' >/dev/null <<<"$feed"
  max_ts="$(<"$LAST_TS_FILE")"

  while IFS=$'\t' read -r id created_at; do
    [[ -n "$id" ]] || continue
    if grep -Fqx "$id" "$SEEN_FILE"; then
      continue
    fi

    if task_is_active; then
      log "mention $id arrived while task is active"
    else
      log "mention $id is waking the agent"
      launch_task
    fi

    printf '%s\n' "$id" >>"$SEEN_FILE"
    if (( created_at > max_ts )); then
      max_ts="$created_at"
    fi
  done < <(jq -r 'sort_by(.created_at)[] | [.id, .created_at] | @tsv' <<<"$feed")

  printf '%s\n' "$max_ts" >"$LAST_TS_FILE"
  tail -n 500 "$SEEN_FILE" >"$SEEN_FILE.tmp"
  mv -f "$SEEN_FILE.tmp" "$SEEN_FILE"
}

main() {
  local feed
  trap cleanup EXIT INT TERM
  install -d -m 0700 "$STATE_DIR"
  touch "$SEEN_FILE"
  chmod 0600 "$SEEN_FILE"
  if [[ ! -s "$LAST_TS_FILE" ]]; then
    date +%s >"$LAST_TS_FILE"
  fi

  render_env
  start_poll_container
  log "dispatcher started"

  while true; do
    if ! docker inspect "$POLL_CONTAINER" >/dev/null 2>&1; then
      log "poll container missing; recreating"
      start_poll_container
    fi
    if feed="$(poll_mentions 2>&1)"; then
      process_mentions "$feed" || log "failed to parse mention feed"
    else
      log "mention poll failed: $feed"
    fi
    sleep "$POLL_INTERVAL_SECONDS"
  done
}

main "$@"
