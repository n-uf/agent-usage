#!/bin/sh
# A stand-in for `claude` in the collector's tests. It never touches a network or a real
# profile: it behaves as the file `mode` in its CLAUDE_CONFIG_DIR says, and leaves notes
# there for the test to read (arguments, environment, working folder, pid, runs).
dir="$CLAUDE_CONFIG_DIR"
mode=$(cat "$dir/mode" 2>/dev/null || echo ok)
pwd > "$dir/pwd.txt"
env | sort > "$dir/env.txt"
ls /dev/fd | tr '\n' ' ' > "$dir/fds.txt"
printf '%s\n' "$@" > "$dir/args.txt"
echo $$ > "$dir/pid.txt"
echo run >> "$dir/runs.txt"

init='{"type":"control_response","response":{"subtype":"success","request_id":"ask-1","response":{"account":{"email":"ann@example.com","organization":"Side Lab"},"models":[{"value":"default"}]}}}'
usage='{"type":"control_response","response":{"subtype":"success","request_id":"ask-2","response":{"rate_limits":{"five_hour":{"utilization":33,"resets_at":"2027-01-15T10:00:00Z"},"seven_day":{"utilization":8,"resets_at":"2027-01-20T00:00:00Z"}}}}}'

case "$mode" in
  crash)
    exit 3 ;;
  hang_ignoring_term)
    # ignores SIGTERM (and so does its child): only SIGKILL to the group ends it
    trap '' TERM
    while :; do sleep 1; done ;;
  hang)
    while :; do sleep 1; done ;;
  orphan)
    # a helper that holds the output open after the leader is gone
    sleep 60 &
    echo $! > "$dir/bg.txt"
    ;;
  background)
    sleep 60 </dev/null >/dev/null 2>&1 &
    echo $! > "$dir/bg.txt"
    ;;
esac

printf '%s\n' '{"type":"system","subtype":"init"}'
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*)
      case "$mode" in
        late_init|never_init) ;;
        no_account) printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ask-1","response":{"models":[]}}}' ;;
        *) printf '%s\n' "$init" ;;
      esac ;;
    *'"get_usage"'*)
      # the folder signs in elsewhere while it runs
      [ -f "$dir/switch-to.json" ] && mv "$dir/switch-to.json" "$dir/.claude.json"
      case "$mode" in
        silent) ;;
        # the numbers first, then who it is
        late_init) printf '%s\n' "$usage"; sleep 0.4; printf '%s\n' "$init" ;;
        locked) printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ask-2","response":{"rate_limits_available":true,"rate_limits":{"five_hour":{"utilization":100,"resets_at":"2027-01-15T10:00:00Z","locked_reason":"five_hour_limit"},"seven_day":{"utilization":8,"resets_at":"2027-01-20T00:00:00Z","locked_reason":null}}}}}' ;;
        empty) printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ask-2","response":{"rate_limits_available":true,"rate_limits":null}}}' ;;
        no_plan|no_account) printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ask-2","response":{"rate_limits_available":false,"rate_limits":null}}}' ;;
        nolimits) printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"ask-2","response":{"rate_limits":null}}}' ;;
        error) printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"ask-2","error":"nope"}}' ;;
        garbage) printf '%s\n' 'not json at all' '{"type":"control_response"' ;;
        *) printf '%s\n' "$usage" ;;
      esac ;;
  esac
done
[ "$mode" = orphan ] && exit 0
exit 0
