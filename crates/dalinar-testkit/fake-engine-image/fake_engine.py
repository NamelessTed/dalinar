"""The fake Engine (test fixture): a tiny OpenAI-compatible server.

Arguments follow crates/dalinar-testkit/engines/fake-engine.toml:
--model FILE --served-model-name NAME --port N, plus setting flags it
ignores. Env FAKE_ENGINE_MODELS is the Model Library mount,
FAKE_ENGINE_LOAD_MS how long "loading" takes (default 1000).

GET  /health                 503 while loading, then 200
GET  /v1/models              the served model name
POST /v1/chat/completions    a canned reply (SSE when "stream": true)
POST /v1/completions         same, completion-shaped
POST /v1/embeddings          one small deterministic vector per input
GET  /dalinar/inspect        what the container sees: /dev/dri, /dev/kfd,
                             whether the Model is readable and the
                             Library writable
"""

import argparse
import json
import os
import signal
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

REPLY = "Hello from the fake Engine."

parser = argparse.ArgumentParser()
parser.add_argument("--model", required=True)
parser.add_argument("--served-model-name", default="fake")
parser.add_argument("--port", type=int, default=8080)
args, rest = parser.parse_known_args()

print("fake engine 0.1.0 starting", flush=True)
print(f"loading model {args.model}", flush=True)
if rest:
    print(f"settings: {' '.join(rest)}", flush=True)
try:
    with open(args.model, "rb") as f:
        f.read(4)
except OSError as e:
    print(f"error: cannot open model {args.model}: {e}", file=sys.stderr, flush=True)
    sys.exit(1)

LOADED_AT = time.monotonic() + int(os.environ.get("FAKE_ENGINE_LOAD_MS", "1000")) / 1000
announced = threading.Event()


def loaded():
    return time.monotonic() >= LOADED_AT


def inspect():
    models_dir = os.environ.get("FAKE_ENGINE_MODELS", "/models")
    try:
        probe = os.path.join(models_dir, ".fake-engine-write-test")
        with open(probe, "w"):
            pass
        os.remove(probe)
        writable = True
    except OSError:
        writable = False
    dri = sorted(os.listdir("/dev/dri")) if os.path.isdir("/dev/dri") else []
    return {
        "dri": dri,
        "kfd": os.path.exists("/dev/kfd"),
        "models_dir": models_dir,
        "models_writable": writable,
        "model_readable": os.access(args.model, os.R_OK),
        "args": sys.argv[1:],
    }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):  # noqa: A002 (the base class's name)
        print(f"request: {self.command} {self.path}", flush=True)

    def send_json(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/health":
            if not loaded():
                return self.send_json(503, {"error": {"code": 503, "message": "Loading model"}})
            if not announced.is_set():
                announced.set()
                print("model loaded; server is ready", flush=True)
            return self.send_json(200, {"status": "ok"})
        if self.path == "/v1/models":
            return self.send_json(200, {"object": "list", "data": [
                {"id": args.served_model_name, "object": "model", "owned_by": "fake-engine"}]})
        if self.path == "/dalinar/inspect":
            return self.send_json(200, inspect())
        self.send_json(404, {"error": {"code": 404, "message": "not found"}})

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        try:
            body = json.loads(self.rfile.read(length) or b"{}")
        except ValueError:
            body = {}
        chat = self.path == "/v1/chat/completions"
        embed = self.path == "/v1/embeddings"
        if not chat and not embed and self.path != "/v1/completions":
            return self.send_json(404, {"error": {"code": 404, "message": "not found"}})
        if not loaded():
            return self.send_json(503, {"error": {"code": 503, "message": "Loading model"}})
        if embed:
            inputs = body.get("input", "")
            inputs = inputs if isinstance(inputs, list) else [inputs]
            data = [{"object": "embedding", "index": i,
                     "embedding": [((sum(json.dumps(x).encode()) + d * 97) % 1000) / 1000
                                   for d in range(8)]}
                    for i, x in enumerate(inputs)]
            return self.send_json(200, {"object": "list", "model": body.get("model"), "data": data,
                                        "usage": {"prompt_tokens": len(inputs),
                                                  "total_tokens": len(inputs)}})
        model = body.get("model", args.served_model_name)
        words = [w + " " for w in REPLY.split(" ")]
        words[-1] = words[-1].rstrip()
        if body.get("stream"):
            self.send_response(200)
            self.send_header("content-type", "text/event-stream")
            self.send_header("connection", "close")
            self.end_headers()
            for w in words:
                choice = {"index": 0, "finish_reason": None}
                if chat:
                    choice["delta"] = {"content": w}
                else:
                    choice["text"] = w
                chunk = {"object": "chat.completion.chunk" if chat else "text_completion",
                         "model": model, "choices": [choice]}
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
                self.wfile.flush()
                time.sleep(0.02)
            self.wfile.write(b"data: [DONE]\n\n")
            self.close_connection = True
            return
        usage = {"prompt_tokens": 8, "completion_tokens": len(words), "total_tokens": 8 + len(words)}
        if chat:
            choice = {"index": 0, "message": {"role": "assistant", "content": REPLY}, "finish_reason": "stop"}
            obj = "chat.completion"
        else:
            choice = {"index": 0, "text": REPLY, "finish_reason": "stop"}
            obj = "text_completion"
        self.send_json(200, {"id": "fake", "object": obj, "model": model,
                             "choices": [choice], "usage": usage})


server = ThreadingHTTPServer(("0.0.0.0", args.port), Handler)


def stop(signum, frame):
    print("received SIGTERM, shutting down", flush=True)
    threading.Thread(target=server.shutdown).start()


signal.signal(signal.SIGTERM, stop)
print(f"listening on 0.0.0.0:{args.port}", flush=True)
server.serve_forever()
print("bye", flush=True)
