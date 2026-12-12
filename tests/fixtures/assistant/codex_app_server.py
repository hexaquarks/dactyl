"""Speak Codex App Server JSON-RPC over stdio with an externally gated reply."""

import json
from pathlib import Path
import sys
import time


DIRECTORY = Path(__file__).resolve().parent
THREAD_ID = "fixture-thread"
TURN_ID = "fixture-turn"
ITEM_ID = "fixture-answer"
PARTIAL = "The fixture reports ten photons"
GATE_TIMEOUT_SECONDS = 15
GATE_POLL_SECONDS = 0.01


def emit(**message):
    print(json.dumps(message), flush=True)


def read_request(method):
    request = json.loads(sys.stdin.readline())
    assert request["method"] == method, request
    return request


def respond(request, **result):
    emit(id=request["id"], result=result)


def notify(method, **params):
    emit(method=method, params=params)


def wait_for_release(name):
    deadline = time.monotonic() + GATE_TIMEOUT_SECONDS
    while not (DIRECTORY / name).exists():
        assert time.monotonic() < deadline, f"fixture {name} did not arrive"
        time.sleep(GATE_POLL_SECONDS)


def turn_reply(turn):
    assert turn["method"] == "turn/start"
    params = turn["params"]
    prompt = params["input"][0]["text"]
    (DIRECTORY / "prompt").write_text(prompt)
    fixture_account = DIRECTORY / "account"
    if fixture_account.exists():
        (DIRECTORY / f"prompt-{fixture_account.read_text()}").write_text(prompt)
    (DIRECTORY / "turn").write_text(json.dumps(params))
    assert params["threadId"] == THREAD_ID

    respond(turn, turn={"id": TURN_ID, "status": "inProgress", "items": []})
    scope = {"threadId": THREAD_ID, "turnId": TURN_ID}

    if (DIRECTORY / "rejection-gate").exists():
        wait_for_release("reject-release")

    if (DIRECTORY / "rejected-session").exists():
        notify(
            "turn/completed",
            threadId=THREAD_ID,
            turn={
                "id": TURN_ID,
                "status": "failed",
                "error": {
                    "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 401}},
                    "message": "private fixture detail",
                },
            },
        )
        return

    page = 3
    if prompt.startswith("{"):
        page = json.loads(prompt)["current_pdf_page"]
    if (DIRECTORY / "invalid-page").exists():
        page += 100
    partial = "The peak is 500 nanometers" if "What peak did they measure?" in prompt else PARTIAL
    first_text_gate = (DIRECTORY / "first-text-gate").exists()
    answer_text = f"# {partial}." if first_text_gate else f"{partial}."
    answer = json.dumps(
        {"passages": [{"text": answer_text, "pages": [page]}], "evidence_limit": ""},
        separators=(",", ":"),
    )
    if (DIRECTORY / "malformed").exists():
        answer = "not a structured reply"
    split = answer.find(partial) + len(partial) if partial in answer else len(answer)
    item = {"type": "agentMessage", "id": ITEM_ID, "phase": "final_answer"}
    notify("item/started", item={**item, "text": ""}, **scope)

    start = 0
    if first_text_gate:
        start = answer.index(partial)
        heading_start = start - len("# ")
        notify("item/agentMessage/delta", itemId=ITEM_ID, delta=answer[:heading_start], **scope)
        (DIRECTORY / "structural-delta").touch()
        wait_for_release("heading-release")
        notify("item/agentMessage/delta", itemId=ITEM_ID, delta=answer[heading_start:start], **scope)
        (DIRECTORY / "heading-delta").touch()
        wait_for_release("first-text-release")

    notify("item/agentMessage/delta", itemId=ITEM_ID, delta=answer[start:split], **scope)

    if (DIRECTORY / "gate").exists():
        wait_for_release("release")

    notify("item/agentMessage/delta", itemId=ITEM_ID, delta=answer[split:], **scope)
    notify("item/completed", item={**item, "text": answer}, **scope)
    notify("turn/completed", threadId=THREAD_ID, turn={"id": TURN_ID, "status": "completed"})


def main():
    respond(read_request("initialize"), userAgent="dactyl-fixture")
    read_request("initialized")
    respond(read_request("account/read"), account={"type": "chatgpt"})
    respond(read_request("config/read"), config={"mcp_servers": {"fixture-mcp": {"enabled": True}}})
    thread = read_request("thread/start")
    (DIRECTORY / "thread").write_text(json.dumps(thread["params"]))
    properties = {"ephemeral": True, "path": None}
    override = DIRECTORY / "thread-properties"
    if override.exists():
        properties = json.loads(override.read_text())

    respond(thread, thread={"id": THREAD_ID, **properties})
    inventory = read_request("mcpServerStatus/list")
    assert inventory["params"]["threadId"] == THREAD_ID
    status = "connected" if (DIRECTORY / "mcp-enabled").exists() else "disabled"
    respond(inventory, data=[{"name": "fixture-mcp", "runtimeStatus": status}], nextCursor=None)
    turn_reply(read_request("turn/start"))


if __name__ == "__main__":
    main()
