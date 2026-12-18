# /// script
# requires-python = ">=3.12,<3.13"
# dependencies = [
#     "huggingface_hub==2.8.0",
#     "tokenizers==0.23.3",
#     "torch==2.16.0",
#     "transformers==5.27.1",
# ]
# ///
"""Local Kinglet inference. Models only rank labels or abstain. No desktop access.

Weights and training details: https://huggingface.co/sahilmahendrakar/Kinglet-2B
Reference: https://github.com/sahilmahendrakar/opendive/tree/e9e71e06c66e8935154cc4015626950b9ede0bd5/fastcu
"""

import argparse
import hashlib
import http.client
import json
import math
import os
import signal
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


HOST = "127.0.0.1"
LIMIT = 128 * 1024
KINGLET = "sahilmahendrakar/Kinglet-2B", "e372a5465c8f4fe39a48f9029d8c78930e30c6b9"
MINILM = "sentence-transformers/all-MiniLM-L6-v2", "1110a243fdf4706b3f48f1d95db1a4f5529b4d41"
FILES = (
    (KINGLET, "gate/model.pt", "97c0c180f67a2d809b442cb79858f0920f54733dbeb8fd897b63819138ec34cd"),
    (MINILM, "tokenizer.json", "be50c3628f2bf5bb5e3a7f17b1f74611b2561a3a27eeab05e5aa30f411572037"),
    (MINILM, "config.json", "953f9c0d463486b10a6871cc2fd59f223b2c70184f49815e7efbcab5d8908b41"),
)

# Kinglet v3a fixed wait label and default 95% recall threshold for 16 options.
# This is a gate on consulting a second model, never permission to act.
WAIT = "Wait: the instruction is not finished yet"
THETA = 5.153695106506348
ROLES = {
    "AXButton": "button",
    "AXLink": "link",
    "AXTab": "tab",
    "AXMenuItem": "menu item",
    "AXDisclosureTriangle": "disclosure triangle",
    "AXRadioButton": "radio button",
}


def assets(install=False):
    if not install:
        os.environ["HF_HUB_OFFLINE"] = "1"
        os.environ.setdefault("TRANSFORMERS_VERBOSITY", "critical")
        os.environ.setdefault("HF_HUB_DISABLE_PROGRESS_BARS", "1")
    os.environ["HF_HUB_DISABLE_TELEMETRY"] = "1"
    from huggingface_hub import hf_hub_download

    paths = {}
    for (repo, revision), name, digest in FILES:
        path = Path(hf_hub_download(repo, name, revision=revision, token=False,
                                    local_files_only=not install))
        with path.open("rb") as f:
            if hashlib.file_digest(f, "sha256").hexdigest() != digest:
                raise ValueError(f"Checksum mismatch for {name}")
        paths[name] = path
    return paths


def element(label, app):
    """Match OpenDive's candidate text format for a macOS AX element."""
    prefix, _, text = label.partition(" ")
    role = ROLES.get(prefix) if text else None
    suffix = f" [{app}]" if app else ""
    if role:
        return f"On screen: {text}{suffix} ({role})"
    return f"On screen: {label}{suffix}"


def validate(data, limit=256):
    def plain(value, limit):
        return (isinstance(value, str) and value.strip() and value.isprintable()
                and len(value.encode()) <= limit)

    if not isinstance(data, dict) or data.keys() - {"goal", "app", "labels"}:
        raise ValueError
    labels, app, goal = data.get("labels"), data.get("app", ""), data.get("goal")
    if (not plain(goal, 512) or (app != "" and not plain(app, 120))
            or not isinstance(labels, list) or not 1 <= len(labels) <= limit
            or not all(plain(label, 256) for label in labels)):
        raise ValueError
    return goal, app, labels


def shortlist(scores, wait):
    if not scores or not all(map(math.isfinite, [wait, *scores])):
        raise ValueError
    order = sorted(range(len(scores)), key=scores.__getitem__, reverse=True)
    margin = wait - scores[order[0]]
    if not math.isfinite(margin):
        raise ValueError
    return {"ready": margin <= THETA, "margin": margin, "indices": order[:16]}


class Gate:
    def __init__(self):
        files = assets()
        os.environ["TOKENIZERS_PARALLELISM"] = "false"
        import torch
        from tokenizers import Tokenizer
        from transformers import BertConfig, BertModel

        torch.set_num_threads(2)
        self.torch = torch
        self.tokenizer = Tokenizer.from_file(str(files["tokenizer.json"]))
        self.tokenizer.enable_padding()
        self.encoder = BertModel(BertConfig.from_json_file(str(files["config.json"])))
        state = torch.load(files["gate/model.pt"], map_location="cpu", weights_only=True)
        self.scale = state.pop("log_scale").clamp(max=math.log(100)).exp()
        weights = {k.removeprefix("encoder.model."): v for k, v in state.items()}
        self.encoder.load_state_dict(weights, strict=True)
        self.encoder.eval()
        self.cache = None
        self.last_use = 0

    def embed(self, texts, length):
        torch = self.torch
        self.tokenizer.enable_truncation(max_length=length)
        batch = self.tokenizer.encode_batch(texts)
        ids = torch.tensor([t.ids for t in batch])
        mask = torch.tensor([t.attention_mask for t in batch])
        tokens = self.encoder(input_ids=ids, attention_mask=mask).last_hidden_state
        pooled = (tokens * mask.unsqueeze(-1)).sum(1) / mask.sum(1, keepdim=True)
        return torch.nn.functional.normalize(pooled, dim=-1)

    def rank(self, goal, app, labels):
        options = [element(label, app) for label in labels]
        # Cache one candidate matrix by exact rendered content and order.
        # Neither the goal nor the original labels are kept between requests.
        fingerprint = hashlib.sha256(json.dumps(options).encode()).digest()
        self.last_use = time.monotonic()
        with self.torch.inference_mode():
            if self.cache is None or self.cache[0] != fingerprint:
                self.cache = fingerprint, self.embed([*options, WAIT], 24)
            query = self.embed([goal], 40)
            logits = self.scale * (query @ self.cache[1].T)
            *scores, wait = logits[0].tolist()
            return shortlist(scores, wait)


def check(gate):
    labels = ["AXButton Inbox", "AXLink Invoices", "AXTab Drafts"]
    for goal, screen, expected in (
        ("open", labels, None),
        ("open Inbox", labels, 0),
        ("open Inbox", labels[::-1], 2),
    ):
        result = gate.rank(*validate({"goal": goal, "app": "Mail", "labels": screen}))
        if result["ready"] != (expected is not None) or (
            expected is not None and result["indices"][0] != expected
        ):
            raise SystemExit("Synthetic Kinglet gate check failed.")
    print("Kinglet gate passed wait, selection and screen reorder checks.")


def checked_choice(value, size):
    if not isinstance(value, dict) or value.keys() != {"index", "probability"}:
        raise ValueError
    index, probability = value["index"], value["probability"]
    if index is not None and (type(index) is not int or not 0 <= index < size):
        raise ValueError
    if type(probability) not in (int, float) or not 0 <= probability <= 1:
        raise ValueError
    return value


def unique_fields(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError
    return result


class Handler(BaseHTTPRequestHandler):
    timeout = 1

    def log_message(self, *args):
        pass  # Never persist requests, even on a parse error.

    def reply(self, status, value):
        body = json.dumps(value, allow_nan=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/health":
            self.reply(200, {"model": "kinglet-gate", "action": self.server.action is not None})
        else:
            self.reply(404, {})

    def do_POST(self):
        if (self.path not in ("/rank", "/choose")
                or self.headers.get_all("Host") != [f"{HOST}:{self.server.server_port}"]
                or len(self.headers.get_all("Content-Type", [])) != 1
                or "Origin" in self.headers or "Transfer-Encoding" in self.headers
                or self.headers.get_content_type() != "application/json"):
            return self.reply(400, {})
        try:
            length, = self.headers.get_all("Content-Length", [])
            if not length.isascii() or not length.isdecimal():
                raise ValueError
            size = int(length)
            if not 0 < size <= LIMIT:
                raise ValueError
            body = self.rfile.read(size)
            if len(body) != size:
                raise ValueError
            choose = self.path == "/choose"
            payload = json.loads(body.decode(), object_pairs_hook=unique_fields)
            args = validate(payload, 16 if choose else 256)
        except (ValueError, RecursionError):
            return self.reply(400, {})
        try:
            if choose:
                if self.server.action is None:
                    return self.reply(503, {})
                result = checked_choice(self.server.action.choose(*args), len(args[2]))
            else:
                result = self.server.gate.rank(*args)
        except (ValueError, RuntimeError):
            return self.reply(503, {})
        self.reply(200, result)


class Server(HTTPServer):
    # Bound backlog and process one request at a time. No inference threads
    # can race the tokenizer settings or pair a query with a stale matrix.
    request_queue_size = 2
    action = None

    def service_actions(self):
        if time.monotonic() - self.gate.last_use >= 5:
            self.gate.cache = None

    def handle_error(self, request, client_address):
        if not isinstance(sys.exception(), (ConnectionError, TimeoutError)):
            print("Kinglet request failed.", file=sys.stderr)


def status(port, action):
    client = http.client.HTTPConnection(HOST, port, timeout=1)
    try:
        client.request("GET", "/health")
        response = client.getresponse()
        data = json.loads(response.read(256))
        if (response.status == 200 and isinstance(data, dict)
                and data.get("model") == "kinglet-gate"
                and (not action or data.get("action") is True)):
            print("Kinglet gate and action model ready." if data.get("action") else "Kinglet gate ready.")
            return
    except (OSError, ValueError, http.client.HTTPException):
        pass
    finally:
        client.close()
    raise SystemExit("Requested Kinglet models unavailable.")


def launch(server, command, env):
    """Keep inference on the main thread. Supervise only the requested child."""
    env["HYPRDRV_KINGLET_PORT"] = str(server.server_port)
    env["HYPRDRV_KINGLET_ACTION"] = "1" if server.action is not None else "0"
    interrupted = 0

    def stop(signum, frame):
        nonlocal interrupted
        interrupted = signum

    server.timeout = 0.1
    signals = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
    previous = {sig: signal.signal(sig, stop) for sig in signals}
    try:
        child = subprocess.Popen(command, env=env)
        try:
            while not interrupted and child.poll() is None:
                server.handle_request()
                server.service_actions()
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)
    if interrupted:
        return 128 + interrupted
    return child.returncode if child.returncode >= 0 else 128 - child.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    install = commands.add_parser("install")
    commands.add_parser("check")
    service = commands.add_parser("service")
    service.add_argument("operation", choices=["run", "status"])
    service.add_argument("--port", type=int, default=18770)
    run = commands.add_parser("launch")
    run.add_argument("child", nargs=argparse.REMAINDER)
    for sub in (install, service, run):
        sub.add_argument("--action", action="store_true", help="include the optional Kinglet action model")
    args = parser.parse_args()
    if args.command == "service":
        if not 1 <= args.port <= 65535:
            parser.error("port must be 1 through 65535")
        if args.operation == "status":
            return status(args.port, args.action)
    if args.command == "launch":
        if not args.child or args.child[0] != "--" or len(args.child) < 2:
            parser.error("launch requires -- followed by the foreground app and its arguments")
    if args.command == "check":
        return check(Gate())
    if args.command == "install":
        assets(install=True)
        if args.action:
            import action
            action.install()
        print("Verified Kinglet gate and action model." if args.action else "Verified Kinglet gate.")
        return
    # Keep model-specific environment changes in the sidecar only.
    env = os.environ.copy()
    gate = Gate()
    gate.rank("open inbox", "Mail", ["Inbox"])
    port = args.port if args.command == "service" else 0
    with Server((HOST, port), Handler) as server:
        server.gate = gate
        if args.action:
            import action
            server.action = action.ActionModel()
        print(f"Kinglet ready at http://{HOST}:{server.server_port}", file=sys.stderr, flush=True)
        if args.command == "launch":
            return launch(server, args.child[1:], env)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    sys.exit(main())
