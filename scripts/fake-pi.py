#!/usr/bin/env python3
"""A stand-in for `pi --mode rpc`, so the self-test can be a CI gate.

The self-test drives the real widgets, and every chat bug reported so far was
in that path — but it needs an agent to talk to, so CI could only run it with
`continue-on-error`, which is a courtesy rather than a gate.

This speaks enough of the protocol for the UI to be exercised end to end:
the handshake, the command/response correlation, and a canned run that emits
the event sequence a real reply produces (`agent_start`, `message_start`,
deltas, `message_end`, `agent_end`, `agent_settled`).

What it deliberately is **not** is a model of pi's behaviour. Every
"measured against pi 1.8.0" note in AGENTS.md was taken against the real
binary, and a fake that encoded those measurements would turn them into
assumptions that agree with themselves forever. The `live_pi` suite stays the
place where pi's actual behaviour is checked; this exists so the *GTK* side
cannot regress unnoticed.
"""

import json
import sys
import threading
import time

VERSION = "1.8.0"

MODELS = [
    {
        "id": "fake-small",
        "name": "Fake Small",
        "api": "openai-completions",
        "provider": "fake",
        "reasoning": True,
        "input": ["text"],
        "contextWindow": 128000,
        "maxTokens": 8192,
    },
    {
        "id": "fake-vision",
        "name": "Fake Vision",
        "api": "openai-completions",
        "provider": "fake",
        "reasoning": False,
        "input": ["text", "image"],
        "contextWindow": 128000,
        "maxTokens": 8192,
    },
]

COMMANDS = [
    {"name": "mcp", "description": "MCP servers", "source": "extension"},
    {"name": "review", "description": "Review the diff", "source": "prompt"},
]

state = {
    "model": MODELS[0],
    "thinking": "off",
    "session": None,
}
out_lock = threading.Lock()


def emit(record):
    """One JSON record per line, flushed: the client reads a line at a time."""
    with out_lock:
        sys.stdout.write(json.dumps(record) + "\n")
        sys.stdout.flush()


def respond(request_id, command, data=None, success=True, error=None):
    record = {
        "type": "response",
        "id": request_id,
        "command": command,
        "success": success,
    }
    if data is not None:
        record["data"] = data
    if error is not None:
        record["error"] = error
    emit(record)


def event(payload):
    emit(payload)


def run(message):
    """The event sequence a real reply produces, in the real order."""
    event({"type": "agent_start"})
    time.sleep(0.05)
    event(
        {
            "type": "message_start",
            "message": {"role": "assistant", "content": []},
        }
    )
    reply = f"PIG-SELFTEST-OK: {message.strip()[:60]}"
    for chunk in (reply[i : i + 8] for i in range(0, len(reply), 8)):
        event(
            {
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "text_delta",
                    "contentIndex": 0,
                    "delta": chunk,
                },
            }
        )
        time.sleep(0.01)
    # `message_end` is authoritative and replaces the accumulated deltas,
    # which is the behaviour the UI has to get right.
    event(
        {
            "type": "message_end",
            "message": {
                "role": "assistant",
                "content": [{"type": "text", "text": reply}],
                "api": "openai-completions",
                "provider": "fake",
                "model": "fake-small",
                "stopReason": "stop",
                "usage": {
                    "input": 120,
                    "output": 16,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "totalTokens": 136,
                    "cost": {
                        "input": 0.0,
                        "output": 0.0,
                        "cacheRead": 0.0,
                        "cacheWrite": 0.0,
                        "total": 0.0,
                    },
                },
            },
        }
    )
    # `agent_end` is not idle; `agent_settled` is.
    event({"type": "agent_end", "messages": []})
    time.sleep(0.02)
    event({"type": "agent_settled", "aborted": False})


def handle(request):
    command = request.get("type", "")
    request_id = request.get("id")

    if command == "subscribe":
        respond(request_id, command)
    elif command == "get_state":
        respond(
            request_id,
            command,
            {
                "model": state["model"],
                "thinkingLevel": state["thinking"],
                "isStreaming": False,
                "isCompacting": False,
                "sessionFile": state["session"],
            },
        )
    elif command == "get_available_models":
        respond(request_id, command, {"models": MODELS})
    elif command == "get_available_thinking_levels":
        respond(request_id, command, {"levels": ["off", "low", "high"]})
    elif command == "set_model":
        provider = request.get("provider", "fake")
        model_id = request.get("modelId", "fake-small")
        found = next(
            (m for m in MODELS if m["id"] == model_id and m["provider"] == provider),
            None,
        )
        if found is None:
            # A model that does not exist is an error, as it is for pi: a
            # success here would let a typo look like a working switch.
            respond(
                request_id,
                command,
                success=False,
                error=f'Model "{provider}/{model_id}" not found',
            )
        else:
            state["model"] = found
            respond(request_id, command)
    elif command == "set_thinking_level":
        state["thinking"] = request.get("level", "off")
        respond(request_id, command)
    elif command == "get_commands":
        respond(request_id, command, {"commands": COMMANDS})
    elif command == "get_session_stats":
        respond(
            request_id,
            command,
            {
                "messages": 2,
                "toolCalls": 0,
                "usage": {
                    "input": 120,
                    "output": 16,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "totalTokens": 136,
                    "cost": {"total": 0.0},
                },
                "contextUsage": {"tokens": 136, "percent": 0.1},
            },
        )
    elif command in ("prompt", "steer", "follow_up"):
        respond(request_id, command, {"disposition": "started"})
        threading.Thread(
            target=run, args=(request.get("message", ""),), daemon=True
        ).start()
    elif command == "switch_session":
        state["session"] = request.get("sessionFile")
        respond(request_id, command, {"cancelled": False})
    elif command == "new_session":
        state["session"] = None
        respond(request_id, command, {"cancelled": False})
    elif command == "abort":
        respond(request_id, command)
        event({"type": "agent_settled", "aborted": True})
    elif command == "clear_queue":
        respond(request_id, command, {"steering": [], "followUps": []})
    elif command == "compact":
        # Pi refuses to compact a small session, and that refusal is an
        # ordinary outcome the UI must report as information.
        respond(
            request_id,
            command,
            success=False,
            error="Nothing to compact (session too small)",
        )
    else:
        # Everything else succeeds with no data: the point is that the UI
        # never waits forever for a response, not that the fake implements
        # the whole protocol.
        respond(request_id, command)


def main():
    if "--version" in sys.argv:
        print(VERSION)
        return 0
    if "--mode" not in sys.argv or "rpc" not in sys.argv:
        print("fake-pi: only --mode rpc is implemented", file=sys.stderr)
        return 2

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except json.JSONDecodeError as e:
            # Malformed input is answered, not ignored: a client waiting on a
            # response it will never get is the failure this protects.
            emit(
                {
                    "type": "response",
                    "command": "parse",
                    "success": False,
                    "error": str(e),
                }
            )
            continue
        try:
            handle(request)
        except Exception as e:  # noqa: BLE001 - a fake must never hang the client
            respond(request.get("id"), request.get("type", "?"), success=False, error=str(e))
    return 0


if __name__ == "__main__":
    sys.exit(main())
