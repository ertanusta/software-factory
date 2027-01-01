#!/bin/bash
# Fake `claude` for tests. Behaviour is chosen with SF_FAKE_SCENARIO; the agent API is
# reached with curl using SF_URL / SF_TOKEN. Mimics stream-json: waits for the first
# user message on stdin, prints events, and (like the real CLI) stays alive until stdin closes.

RESUME=""
prev=""
for a in "$@"; do
  [ "$prev" = "--resume" ] && RESUME="$a"
  prev="$a"
done
[ -n "$SF_FAKE_LOG" ] && echo "resume=$RESUME" >> "$SF_FAKE_LOG"
[ -n "$SF_FAKE_LOG" ] && { printf '%s\n' "$*"; echo "--- end args ---"; } >> "$SF_FAKE_LOG.args"

api() { # method path [body]
  local body="${3-}"
  [ -z "$body" ] && body='{}'
  curl -s -X "$1" -H "Authorization: Bearer $SF_TOKEN" -H 'Content-Type: application/json' -d "$body" "$SF_URL/api/agent/$2" > /dev/null
}

init() { echo '{"type":"system","subtype":"init","session_id":"fake-1"}'; }
result() { echo '{"type":"result","subtype":"success","is_error":false,"session_id":"fake-1","total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'; }
chatter() {
  echo '{"type":"assistant","message":{"content":[{"type":"text","text":"working on it"},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"echo hi"}}]}}'
  echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","content":"hi","is_error":false}]}}'
}
spec() { api PUT spec '{"markdown":"# Spec\n\n## Scope\n- B-1: something\n- AC-1: start; act; result (B-1)"}'; }

IFS= read -r first || exit 0
# first 600 characters of the first message go to a separate file (so resume= lines are not broken)
[ -n "$SF_FAKE_LOG" ] && echo "first=$(printf '%s' "$first" | cut -c1-600)" >> "$SF_FAKE_LOG.first"
if [ "$SF_FAKE_SCENARIO" = "fresh" ]; then
  # Session id by task: s-<task key> (the old id on resume)
  tk=$(printf '%s' "$first" | grep -o 'Develop task [A-Z0-9-]*' | head -1 | awk '{print $3}')
  if [ -n "$RESUME" ]; then SID="$RESUME"; else SID="s-$tk"; fi
  echo "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"$SID\"}"
else
  init
fi
chatter

case "$SF_FAKE_SCENARIO" in
  fresh)
    # Fresh session per task: reads the active task, behaves by its title, ends the turn without saying `done`
    task=$(curl -s -H "Authorization: Bearer $SF_TOKEN" "$SF_URL/api/agent/tasks/current")
    title=$(echo "$task" | grep -o '"title":"[^"]*"' | head -1 | cut -d'"' -f4)
    fres() { echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"$SID\",\"total_cost_usd\":0.01,\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}"; }
    case "$title" in
      *ask*)
        if [ -z "$RESUME" ]; then
          options='[]'
          case "$title" in *suggested*) options='[{"label":"a"},{"label":"b","recommended":true}]' ;; esac
          api POST ask '{"questions":[{"id":"q1","topic":"t","question":"Which one?","options":'"$options"'}]}'
          fres
          IFS= read -r msg || exit 0
          [ -n "$SF_FAKE_LOG" ] && printf '%s\n' "$msg" >> "$SF_FAKE_LOG.msgs"
        fi
        api POST tasks/current/done ;;
      *note*) api POST tasks/current/done '{"note":"added X"}' ;;
      *commit*) echo x > f.txt; git add f.txt; git commit -qm x; api POST tasks/current/done ;;
      *linger*)
        # The task finishes, but the process lives a while longer after stdin closes (task switch gap)
        api POST tasks/current/done; fres
        while IFS= read -r _; do :; done
        sleep 1; exit 0 ;;
      *slow*)
        # Finishes the task but closes the turn late; messages arriving meanwhile are recorded in the old session
        api POST tasks/current/done; sleep 1; fres
        while IFS= read -r line; do [ -n "$SF_FAKE_LOG" ] && printf '%s\n' "$line" >> "$SF_FAKE_LOG.old"; fres; done
        exit 0 ;;
      *wait*)
        # Waits for the user message, records it, then finishes the task
        IFS= read -r msg || exit 0
        [ -n "$SF_FAKE_LOG" ] && printf '%s\n' "$msg" >> "$SF_FAKE_LOG.msgs"
        api POST tasks/current/done ;;
      *) api POST tasks/current/done ;;
    esac
    fres ;;
  analysis-done)
    spec; api POST done; result ;;
  ask)
    if [ -z "$RESUME" ]; then
      api POST ask '{"questions":[{"id":"q1","topic":"t","question":"Which one?","options":[]}]}'
      result
      IFS= read -r _ || exit 0
    fi
    spec; api POST done; result ;;
  ask-big|ask-big-handoff)
    # Asks a question with a large context (ask-big-handoff: writes a handoff note first); in a fresh
    # session finishes directly
    case "$first" in *"fresh session"*) fresh=1 ;; esac
    if [ -z "$RESUME" ] && [ -z "$fresh" ]; then
      echo '{"type":"assistant","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":4500,"cache_creation_input_tokens":400,"output_tokens":50},"content":[{"type":"text","text":"big"}]}}'
      [ "$SF_FAKE_SCENARIO" = "ask-big-handoff" ] && api POST handoff '{"markdown":"NOTE-123"}'
      api POST ask '{"questions":[{"id":"q1","topic":"t","question":"Which one?","options":[]}]}'
      result
      IFS= read -r _ || exit 0
    fi
    spec; api POST done; result ;;
  limit)
    # First turn hits the usage limit; after the reset message the analysis finishes
    if [ -z "$RESUME" ]; then
      echo "{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"rejected\",\"resetsAt\":$(( $(date +%s) + 3600 )),\"rateLimitType\":\"five_hour\"}}"
      echo '{"type":"assistant","message":{"content":[{"type":"text","text":"You'"'"'ve hit your 5-hour limit · resets 12am (Europe/Istanbul)"}]}}'
      echo '{"type":"result","subtype":"success","is_error":true,"session_id":"fake-1"}'
      IFS= read -r _ || exit 0
    fi
    spec; api POST done; result ;;
  silent)
    result
    while IFS= read -r _; do result; done
    exit 0 ;;
  dev)
    api POST tasks/next; api POST phase '{"phase":"dev"}'
    api POST tasks/current/done; api POST done; result ;;
  auto)
    stage=$(curl -s -H "Authorization: Bearer $SF_TOKEN" "$SF_URL/api/agent/status" | grep -o '"stage":"[a-z]*"' | cut -d'"' -f4)
    case "$stage" in
      analysis) spec; api POST done ;;
      planning) api POST tasks '{"title":"T1","plan":"do it (AC-1)"}'; api POST done ;;
      development) api POST tasks/next; api POST tasks/current/done; api POST done ;;
    esac
    result ;;
  ctx)
    # Two assistant events: only the last one's usage counts (100+5000+400)
    echo '{"type":"assistant","message":{"usage":{"input_tokens":1,"cache_read_input_tokens":2,"cache_creation_input_tokens":3,"output_tokens":4},"content":[{"type":"text","text":"early"}]}}'
    echo '{"type":"assistant","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":5000,"cache_creation_input_tokens":400,"output_tokens":50},"content":[{"type":"text","text":"late"}]}}'
    result ;;
  totals)
    # A resumed session: running totals with subagents (`modelUsage`), one search by a subagent
    echo '{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"cache_read_input_tokens":50},"content":[{"type":"tool_use","id":"r1","name":"Read","input":{"file_path":"a"}}]}}'
    echo '{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"cache_read_input_tokens":50},"content":[{"type":"text","text":"same reply"}]}}'
    echo '{"type":"assistant","parent_tool_use_id":"tu1","message":{"id":"s1","usage":{"input_tokens":9},"content":[{"type":"tool_use","id":"g1","name":"Grep","input":{"pattern":"x"}}]}}'
    echo '{"type":"result","subtype":"success","is_error":false,"session_id":"fake-1","total_cost_usd":1.5,"usage":{"input_tokens":1,"output_tokens":1},"modelUsage":{"a":{"inputTokens":10,"outputTokens":20,"cacheReadInputTokens":300,"cacheCreationInputTokens":40},"b":{"inputTokens":1,"outputTokens":2,"cacheReadInputTokens":3,"cacheCreationInputTokens":4}}}' ;;
  multi)
    # Three turns: usage per turn (10 + 5), a subagent and an assistant message with zero usage do not
    # change the context, a zero-usage result after an error does not reset the accumulation
    echo '{"type":"assistant","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":5000,"cache_creation_input_tokens":400,"output_tokens":50},"content":[{"type":"text","text":"t1"}]}}'
    echo '{"type":"result","subtype":"success","is_error":false,"session_id":"fake-1","total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":100,"cache_creation_input_tokens":20}}'
    echo '{"type":"assistant","message":{"usage":{"input_tokens":200,"cache_read_input_tokens":6000,"cache_creation_input_tokens":300,"output_tokens":50},"content":[{"type":"text","text":"t2"}]}}'
    echo '{"type":"assistant","parent_tool_use_id":"tu1","message":{"usage":{"input_tokens":9,"cache_read_input_tokens":90000,"cache_creation_input_tokens":9,"output_tokens":9},"content":[{"type":"text","text":"sub"}]}}'
    echo '{"type":"assistant","message":{"usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":0},"content":[{"type":"text","text":"synthetic"}]}}'
    echo '{"type":"result","subtype":"success","is_error":false,"session_id":"fake-1","total_cost_usd":0.02,"usage":{"input_tokens":5,"output_tokens":2,"cache_read_input_tokens":200,"cache_creation_input_tokens":30}}'
    echo '{"type":"result","subtype":"error_during_execution","is_error":true,"session_id":"fake-1","total_cost_usd":0.02,"usage":{"input_tokens":0,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}'
    ;;
  gate|gate-fail)
    # In development finishes the task; in Test the gate fails on the first round then passes, gate-fail
    # always fails
    stage=$(curl -s -H "Authorization: Bearer $SF_TOKEN" "$SF_URL/api/agent/status" | grep -o '"stage":"[a-z]*"' | cut -d'"' -f4)
    [ -n "$SF_FAKE_LOG" ] && echo "$stage slot=$SF_SLOT" >> "$SF_FAKE_LOG.slots"
    case "$stage" in
      development) api POST tasks/current/done ;;
      test)
        n=$(cat "$SF_FAKE_LOG.tests" 2>/dev/null | wc -l | tr -d ' '); echo x >> "$SF_FAKE_LOG.tests"
        if [ "$SF_FAKE_SCENARIO" = gate ] && [ "$n" -ge 1 ]; then api POST test-report '{"passed":true,"report":"ok","failures":[]}'
        else api POST test-report '{"passed":false,"report":"login broken","failures":["POST /login returns 500"]}'; fi ;;
    esac
    result ;;
  chain|chain-taint)
    # In development commits the active task and finishes it (a chain fix task also writes the `fixed` file);
    # in Chain (Prompt node) writes a line and reports passed. chain-taint: if the task plan contains
    # external feedback, also commits a protected CI file
    stage=$(curl -s -H "Authorization: Bearer $SF_TOKEN" "$SF_URL/api/agent/status" | grep -o '"stage":"[a-z]*"' | cut -d'"' -f4)
    case "$stage" in
      development)
        task=$(curl -s -H "Authorization: Bearer $SF_TOKEN" "$SF_URL/api/agent/tasks/current")
        key=$(echo "$task" | grep -o '"key":"[^"]*"' | head -1 | cut -d'"' -f4)
        title=$(echo "$task" | grep -o '"title":"[^"]*"' | head -1 | cut -d'"' -f4)
        echo "$key" > "work-$key.txt"
        case "$title" in *Zincir*|*chain*) touch fixed ;; esac
        if [ "$SF_FAKE_SCENARIO" = chain-taint ]; then
          case "$task" in *external-feedback*) mkdir -p .github/workflows && echo x > .github/workflows/ci.yml ;; esac
        fi
        api POST commit "{\"message\":\"$key\"}"
        api POST tasks/current/done ;;
      chain)
        [ -n "$SF_FAKE_LOG" ] && echo "chain $PWD" >> "$SF_FAKE_LOG.chain"
        api POST node-result '{"passed":true,"summary":"ok","failures":[]}' ;;
    esac
    result ;;
  hold) ;;  # stay busy without ending the turn
  *) result ;;
esac

while IFS= read -r _; do :; done
exit 0
