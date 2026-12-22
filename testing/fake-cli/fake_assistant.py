"""Stand-in for the Claude Code / Codex CLIs in tests: speaks their JSON event formats,
answers from the prompt and the working directory, and logs how it was called."""
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request


def main(provider):
    args = sys.argv[1:]
    if args in (["auth", "login"], ["login"]):
        return sign_in(provider, args)
    if provider == "codex" and args == ["app-server"]:
        return model_server()
    if provider == "claude" and "--input-format" in args:
        return claude_models(args)
    prompt = sys.stdin.read()
    cwd = os.getcwd()
    write_log({"provider": provider, "args": args, "cwd": cwd, "prompt": prompt})

    questions = [l[len("Question: "):] for l in prompt.splitlines() if l.startswith("Question: ")]
    question = questions[-1] if questions else prompt.strip()
    resumed = "--resume" in args if provider == "claude" else "resume" in args
    entries = sorted(e for e in os.listdir(cwd) if not e.startswith("."))
    answer = f"{'(follow-up) ' if resumed else ''}About “{question}”: I can see {', '.join(entries[:3])} in the **checkout**."
    if question == "refs":
        answer = references(provider, args, prompt, cwd)
    if question.startswith("tools:"):
        answer = call_tools(provider, args, json.loads(question[len("tools:"):]))
    if question in ("comments", "comments:wait"):
        answer = comments(provider, args, prompt, question.endswith(":wait"))
    if question == "revise":
        answer = revise(provider, args)
    if question == "Plan this walkthrough.":
        files = changed_files(prompt)
        split = max(1, len(files) // 2)
        blocks = [{"title": "First part", "description": "Check the **initial changes** against [the issue](https://example.test/issues/42).", "files": files[:split]}]
        if files[split:]:
            blocks.append({"title": "Second part", "description": "Check the remaining changes.", "files": files[split:]})
        tools = Tools(provider, args)
        _, diff = tools.call("file_diff", {"path": files[0]})
        for start, count in hunks(diff):
            if count > 1:
                blocks[0]["files"][:1] = [
                    {"path": files[0], "side": "RIGHT", "start_line": start, "end_line": start + 1},
                    {"path": files[0], "side": "RIGHT", "start_line": start + 1, "end_line": start + 1},
                ]
                break
        tools.call("set_plan", {
            "goal": "[Issue #42](https://example.test/issues/42) requests **capacity checks**. Review the `warehouse` changes.",
            "blocks": blocks,
            "excluded": [],
        })
        answer = "Plan ready."
    if question.startswith("Write the review summary"):
        tools = Tools(provider, args)
        tools.call("list_findings", {})
        prs = [a["prs"] for a in json.loads(tools.call("list_agents", {})[1]) if a["current"]][0]
        tools.call("set_summaries", {"summaries": [{"pr": pr, "text": f"The **capacity checks** in #{pr} hold up. Please cover the edge case before merging."} for pr in prs]})
        answer = "Summary ready."
    if question == "Review this block.":
        tools = Tools(provider, args)
        match = re.search(r"reviewing walkthrough block (\d+): .*?Whole plan in reading order: (.*)", prompt)
        files = json.loads(match[2])["blocks"][int(match[1]) - 1]["files"]
        notes = [{"title": "Capacity includes reserved stock",
                  "context": "The **pick list** reserves stock before checkout. [Issue #42](https://example.test/issues/42) counts those reservations against the bin limit.",
                  "locations": files[:1] + files[2:3]}]
        if len(files) > 1:
            notes.append({"title": "Why equality matters",
                          "context": "The import job fills a bin to its **exact limit** in a single batch. Rejecting equality would reject the last item.",
                          "locations": files[1:2] + files[3:4]})
        tools.call("set_locations", {"notes": notes})
        tools.call("suggest_draft_comment", {
            "path": changed_files(prompt)[-1], "body": "Check this edge case.",
        })
        answer = "Review ready."
    if "Automatic follow-up, no new reviewer instruction." in prompt:
        mail = json.loads(prompt.splitlines()[0].split(": ", 1)[1])
        answer = f"Assessed {len(mail)} updates."
        if any(m["sender"].startswith("loaded:") for m in mail):
            tools = Tools(provider, args)
            ok, patch = tools.call("inspect_delta", {})
            if "New paths (JSON):" in prompt:
                tools.call("replan_after_reload", {"assignments": {}, "affected": ["First part"]})
            else:
                tools.call("list_findings", {})
                tools.call("list_drafts", {})
                impact, reason = "needs_review", "The patch adds new behavior."
                if ok and "+New review scope" in patch:
                    impact, reason = "no_impact", "Only the notes changed."
                elif ok and "+Requested fix" in patch:
                    impact, reason = "feedback_applied", "Only the requested guard changed."
                elif ok and "+Renamed variable" in patch:
                    impact, reason = "mechanical", "Only a local variable changed names."
                tools.call("assess_block", {"impact": impact, "reason": reason})
        if mail[0]["text"] == "relay":
            Tools(provider, args).call("send_message", {
                "agent_id": mail[0]["sender"], "text": "relay", "intent": "information",
            })
    if question.startswith("say:"):
        answer = question[len("say:"):].replace("\\n", "\n")

    def emit(event):
        print(json.dumps(event), flush=True)

    if provider == "claude":
        emit({"type": "system", "subtype": "init", "session_id": "fake-claude-session", "cwd": cwd})
        if question == "fail":
            emit({"type": "result", "subtype": "success", "is_error": True, "result": "Something went wrong (fake)"})
            return
        if question == "expired":
            emit({"type": "result", "subtype": "success", "is_error": True, "result": "Failed to authenticate: OAuth session expired and could not be refreshed"})
            return
        # `{wait}` in an answer holds the stream there until the test says go.
        for word in answer.split(" "):
            if word == "{wait}":
                wait_for_go()
                continue
            emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": word + " "}}})
        answer = answer.replace("{wait} ", "")
        emit({"type": "assistant", "message": {"content": [{"type": "text", "text": answer}]}})
        emit({"type": "result", "subtype": "success", "is_error": False, "result": answer})
    else:
        emit({"type": "thread.started", "thread_id": "fake-codex-thread"})
        emit({"type": "turn.started"})
        if question == "fail":
            emit({"type": "turn.failed", "error": {"message": json.dumps({"type": "error", "status": 400, "error": {"message": "model not available (fake)"}})}})
            sys.exit(1)
        emit({"type": "item.completed", "item": {"id": "item_0", "type": "agent_message", "text": answer}})
        emit({"type": "turn.completed", "usage": {}})


def call_tools(provider, args, steps):
    """Calls the app's review tools in order (`["wait"]` holds until the test says go) and
    answers with their results, one per line."""
    tools = Tools(provider, args)
    lines = []
    for step in steps:
        if step == ["wait"]:
            wait_for_go()
            continue
        name, arguments = step
        ok, text = tools.call(name, arguments)
        lines.append(f"{name}: {text if ok else 'error: ' + text}")
    return "\n".join(lines)


def comments(provider, args, prompt, wait):
    """Review comments as a CLI would add them: on two changed lines of the first changed file
    (with a suggestion), on that whole file, and on a file outside the range. `wait`: holds after
    the first one until the test says go."""
    tools = Tools(provider, args)
    path, start = first_change(tools, prompt)
    tools.call("add_draft_comment", {"path": path, "start_line": start, "end_line": start + 1, "body": "This could be **simpler**:\n```suggestion\nsimpler();\n```"})
    if wait:
        wait_for_go()
    tools.call("add_draft_comment", {"path": path, "body": "Needs a test."})
    tools.call("add_draft_comment", {"path": "nowhere/Missing.php", "start_line": 3, "body": "Lost."})
    return "I added two comments."


def revise(provider, args):
    """Lists the drafts, rewrites the first one it wrote, deletes the second, and edits one that
    doesn't exist."""
    tools = Tools(provider, args)
    _, listing = tools.call("list_drafts", {})
    mine = []
    for i, line in enumerate(lines := listing.splitlines()):
        if line.startswith("[d") and line.endswith("— by you:"):
            body = [l[2:] for l in lines[i + 1:] if l.startswith("> ")][:1]
            mine.append((line[1:line.index("]")], body[0] if body else ""))
    (first, body), (second, _) = mine[:2]
    tools.call("edit_draft", {"ref": first, "body": f"Revised: {body}"})
    tools.call("delete_draft", {"ref": second})
    tools.call("edit_draft", {"ref": "d99", "body": "Nothing."})
    return "Revised."


class Tools:
    """The app's MCP server, found the way each CLI is told about it: Claude's `--mcp-config`,
    Codex's `-c mcp_servers.wispy={url=…, bearer_token_env_var=…}`."""

    def __init__(self, provider, args):
        if provider == "claude":
            server = json.loads(args[args.index("--mcp-config") + 1])["mcpServers"]["wispy"]
            self.url, self.auth = server["url"], server["headers"]["Authorization"]
        else:
            config = next(a for a in args if a.startswith("mcp_servers.wispy="))
            self.url = re.search(r'url="([^"]+)"', config).group(1)
            self.auth = "Bearer " + os.environ[re.search(r'bearer_token_env_var="([^"]+)"', config).group(1)]
        self.next_id = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "fake", "version": "0"}})
        self.rpc("notifications/initialized", None)
        self.names = [t["name"] for t in self.rpc("tools/list", {})["tools"]]

    def call(self, name, arguments):
        """(ok, text) of a tool call; logged."""
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})
        text = "".join(c["text"] for c in result["content"])
        write_log({"tool": name, "arguments": arguments, "result": text, "isError": result.get("isError", False)})
        return not result.get("isError", False), text

    def rpc(self, method, params):
        message = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            self.next_id += 1
            message.update(id=self.next_id, params=params)
        request = urllib.request.Request(
            self.url,
            data=json.dumps(message).encode(),
            headers={"Content-Type": "application/json", "Accept": "application/json, text/event-stream", "Authorization": self.auth},
        )
        with urllib.request.urlopen(request) as response:
            body = response.read()
        return json.loads(body)["result"] if body else None


def wait_for_go():
    """Holds until the test creates `<log>.go`, so it can change things meanwhile."""
    go = os.environ["WISPY_FAKE_LOG"] + ".go"
    while not os.path.exists(go):
        time.sleep(0.05)
    os.remove(go)


def changed_files(prompt):
    """The changed files the prompt lists (`- path (modified, +3 −1)`)."""
    listing = prompt.split("without their changes", 1)[1].split("\n\n", 1)[0].splitlines()[1:]
    return [l[2:].rsplit(" (", 1)[0] for l in listing if l.startswith("- ")]


def hunks(diff):
    """(head start, line count) of each hunk of a diff."""
    for line in diff.splitlines():
        if line.startswith("@@"):
            new = line.split("+", 1)[1].split(" ", 1)[0].split(",")
            yield int(new[0]), int(new[1]) if len(new) > 1 else 1


def first_change(tools, prompt):
    """The first changed file with a hunk of several lines, and that hunk's first head line (from
    its `file_diff`)."""
    for path in changed_files(prompt):
        _, diff = tools.call("file_diff", {"path": path})
        for start, count in hunks(diff):
            if count > 1:
                return path, start


def references(provider, args, prompt, cwd):
    """An answer citing code the way the CLIs do: a changed line range of the first changed file,
    its bare name, the same file by its absolute path in the checkout (as Codex does), a file
    hidden by the filter, a checkout file outside the range, and things that look like paths or
    files but aren't (a glob, an identifier with slashes, code), and a list of lines."""
    tools = Tools(provider, args)
    changed = first_change(tools, prompt)
    _, diff = tools.call("file_diff", {"path": changed[0]})
    covered = {n for start, count in hunks(diff) for n in range(start, start + count)}
    diffed = set(changed_files(prompt))
    hidden = [l[2:] for l in prompt.split("hid these", 1)[1].split("\n\n", 1)[0].splitlines()[1:]] if "hid these" in prompt else []
    other = next(
        rel
        for root, dirs, files in sorted(os.walk(cwd))
        for rel in sorted(os.path.relpath(os.path.join(root, f), cwd) for f in files)
        if "/" in rel and not rel.startswith(".") and rel not in diffed and rel not in hidden
    )
    path, start = changed
    lines = [
        f"The change is in `{path}:{start}-{start + 1}`, see `{os.path.basename(path)}`",
        f"and `{os.path.join(cwd, path)}:{start}`; it calls `{other}:1` and sets `this.state`.",
        f"The `{os.path.dirname(path)}/*.php` files assert `order/germany-gross-order-import/order-create`.",
    ]
    if hidden:
        lines.append(f"The hidden `{hidden[0]}:1` too.")
    lines.append(f"Same in `{os.path.basename(path)}:{start}, {start + 1}-{start + 2}`.")
    # An unchanged line just above the change (only the side-by-side view has it).
    above = max(n for n in range(1, start) if n not in covered)
    lines.append(f"Unchanged: `{path}:{above}`.")
    return " ".join(lines)


def write_log(entry):
    log = os.environ.get("WISPY_FAKE_LOG")
    if log:
        with open(log, "a") as f:
            f.write(json.dumps(entry) + "\n")


def sign_in(provider, args):
    """Like `claude auth login` / `codex login`: prints the sign-in page (Claude's as a terminal
    hyperlink, Codex's after its localhost callback), then "completes" the sign-in."""
    write_log({"provider": provider, "args": args, "browser": os.environ.get("BROWSER")})
    url = f"https://{provider}.example.test/oauth/authorize?state=fake"
    if provider == "claude":
        print("Opening browser to sign in\u2026")
        print(f"If the browser didn't open, visit: \x1b]8;;{url}\x07{url}\x1b]8;;\x07")
        print("Paste code here if prompted > ", end="", flush=True)
        time.sleep(0.5)
        print("\nLogin successful.", flush=True)
    else:
        print("Starting local login server on http://localhost:1455.")
        print(f"If your browser did not open, navigate to this URL to authenticate:\n\n{url}", flush=True)
        time.sleep(0.5)
        print("Successfully logged in", flush=True)


def model_server():
    """Model discovery only; enforce initialization and exercise pagination/notifications."""
    initialized = False
    for line in sys.stdin:
        message = json.loads(line)
        method = message["method"]
        mode = os.environ.get("WISPY_FAKE_MODELS", "ok")
        if method == "initialized":
            initialized = True
            continue
        if mode == "timeout":
            time.sleep(60)
        if method == "initialize":
            result = {"userAgent": "fake-codex"}
        else:
            assert method == "model/list" and initialized
            if mode == "error":
                print(json.dumps({"id": message["id"], "error": {"code": -1, "message": "Sign in to Codex (fake)"}}), flush=True)
                continue
            cursor = message["params"].get("cursor")
            model = "fake-fast" if cursor is None else "fake-deep"
            result = {"data": [{"model": model, "displayName": model.title(), "isDefault": cursor is None,
                "supportedReasoningEfforts": [{"reasoningEffort": effort} for effort in (["low", "high"] if cursor is None else ["high", "xhigh"])]}],
                "nextCursor": "page2" if cursor is None else None}
            result["data"].append({"model": "hidden", "displayName": "Hidden", "isDefault": False, "hidden": True, "supportedReasoningEfforts": []})
        print(json.dumps({"method": "notification", "params": {}}), flush=True)
        print(json.dumps({"id": message["id"], "result": result}), flush=True)


def claude_models(args):
    """Claude Code's `initialize` handshake (model discovery only, hooks off). WISPY_FAKE_MODELS:
    `no-mythos` (an account without it), `unresolved` (a CLI that doesn't say what its aliases stand
    for), `error`, `timeout`."""
    write_log({"provider": "claude", "args": args, "discovery": True})
    assert json.loads(args[args.index("--settings") + 1]) == {"disableAllHooks": True}
    mode = os.environ.get("WISPY_FAKE_MODELS", "ok")
    message = json.loads(sys.stdin.readline())
    assert message["request"]["subtype"] == "initialize"
    if mode == "timeout":
        time.sleep(60)
    print(json.dumps({"type": "system", "subtype": "hook_started"}), flush=True)
    if mode == "error":
        response = {"subtype": "error", "request_id": message["request_id"], "error": "Not logged in (fake)"}
    else:
        efforts = ["low", "medium", "high", "xhigh", "max"]
        models = [{"value": v, "displayName": n, "supportedEffortLevels": efforts} for v, n in
            [("default", "Default (recommended)"), ("opus", "Opus 5.5"), ("sonnet", "Sonnet 5.5"), ("claude-opus-4-8", "Opus 4.8")]]
        if mode != "no-mythos":
            models += [{"value": f"claude-mythos-5-{v}", "displayName": f"Mythos 5.{v}", "supportedEffortLevels": efforts} for v in (2, 1)]
        if mode != "unresolved":
            aliases = {"default": "claude-opus-5-5", "opus": "claude-opus-5-5", "sonnet": "claude-sonnet-5-5"}
            for model in models:
                model["resolvedModel"] = aliases.get(model["value"], model["value"])
        response = {"subtype": "success", "request_id": message["request_id"], "response": {"commands": [], "models": models}}
    print(json.dumps({"type": "control_response", "response": response}), flush=True)
    sys.stdin.read()
