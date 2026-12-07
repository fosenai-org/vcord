#!/usr/bin/env python3
"""Credential-injecting forward to one model endpoint (benchmark tool).

The agent container sits on an internal network with no route out; this proxy
is its only peer. It forwards only the declared model API paths to BENCH_UPSTREAM and replaces the
sentinel credentials the agent holds with the real ones from its own
environment, so the real key never enters the agent's container and no other
host is reachable.

Responses are relayed with HTTP/1.1 chunked encoding, so an interrupted
response stays visibly interrupted: if the upstream fails mid-stream, or a
server-sent-event stream ends without `message_stop`, the proxy closes the
connection without the final chunk and the client sees an error (and can
retry) instead of a clean, truncated reply. Every request is logged to
BENCH_PROXY_LOG (JSON lines; no headers, no bodies).
"""
import http.client
import json
import os
import socket
import sys
import time
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

UPSTREAM = urllib.parse.urlsplit(os.environ["BENCH_UPSTREAM"].rstrip("/"))
API_KEY = os.environ.get("ANTHROPIC_API_KEY")
AUTH_TOKEN = os.environ.get("ANTHROPIC_AUTH_TOKEN")
LOG = os.environ.get("BENCH_PROXY_LOG")
SENTINEL = os.environ.get("BENCH_SENTINEL", "cordbench-sentinel-not-a-key")
MODEL_PATHS = {"/v1/messages", "/v1/messages/count_tokens"}
MAX_REQUEST_BYTES = 16 * 1024 * 1024
HOP = {"connection", "keep-alive", "proxy-connection", "transfer-encoding", "te", "trailer", "upgrade", "host",
       "content-length"}


def log(entry):
    if not LOG:
        return
    try:
        with open(LOG, "a") as handle:
            handle.write(json.dumps(entry) + "\n")
    except OSError:
        pass


def request_error(method, target, headers):
    """An endpoint proxy, never a general HTTP tunnel or provider admin API."""
    parsed = urllib.parse.urlsplit(target)
    if method != "POST" or parsed.scheme or parsed.netloc or parsed.fragment \
            or parsed.path not in MODEL_PATHS:
        return "method or path is not an allowed model API"
    if parsed.query not in ("", "beta=true"):
        return "query is not an allowed model API option"
    if headers.get("x-api-key") != SENTINEL and headers.get("authorization") != "Bearer " + SENTINEL:
        return "missing sentinel credentials"
    if headers.get("transfer-encoding"):
        return "streamed request bodies are not supported"
    try:
        length = int(headers.get("content-length", "0"))
    except (ValueError, TypeError):
        return "invalid request length"
    if not 0 < length <= MAX_REQUEST_BYTES:
        return "request length outside the supported limit"
    return None


class MessageStop:
    """Recognize a complete SSE event, independent of HTTP read boundaries."""
    def __init__(self):
        self.pending = b""
        self.event = b""
        self.data = []
        self.event_bytes = 0
        self.stopped = False

    def feed(self, chunk):
        self.pending += chunk
        while b"\n" in self.pending:
            line, self.pending = self.pending.split(b"\n", 1)
            line = line.removesuffix(b"\r")
            self.event_bytes += len(line)
            if self.event_bytes > MAX_REQUEST_BYTES:
                raise ValueError("SSE event exceeds supported limit")
            if not line:
                if self.event == b"message_stop":
                    try:
                        value = json.loads(b"\n".join(self.data))
                    except (ValueError, UnicodeError):
                        raise ValueError("invalid message_stop event") from None
                    if not isinstance(value, dict) or value.get("type") != "message_stop":
                        raise ValueError("message_stop event type mismatch")
                    self.stopped = True
                self.event, self.data, self.event_bytes = b"", [], 0
            elif not line.startswith(b":"):
                field, _, value = line.partition(b":")
                value = value.removeprefix(b" ")
                if field == b"event":
                    self.event = value
                elif field == b"data":
                    self.data.append(value)
        if self.event_bytes + len(self.pending) > MAX_REQUEST_BYTES:
            raise ValueError("SSE event exceeds supported limit")


class Forward(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # the JSON log below is the record
        pass

    def forward(self):
        started = time.time()
        entry = {"ts": round(started, 3), "method": self.command, "path": self.path.split("?")[0]}
        error = request_error(self.command, self.path, self.headers)
        if error:
            self.send_error(403, error)
            self.close_connection = True
            log({**entry, "status": 403, "result": "denied", "bytes": 0,
                 "seconds": round(time.time() - started, 3)})
            return
        length = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(length) if length else None
        headers = {k: v for k, v in self.headers.items() if k.lower() not in HOP}
        for k in list(headers):
            if k.lower() in ("x-api-key", "authorization", "accept-encoding"):
                del headers[k]
        headers["Accept-Encoding"] = "identity"
        if API_KEY:
            headers["x-api-key"] = API_KEY
        if AUTH_TOKEN:
            headers["Authorization"] = "Bearer " + AUTH_TOKEN
        make = http.client.HTTPSConnection if UPSTREAM.scheme == "https" else http.client.HTTPConnection
        conn = make(UPSTREAM.hostname, UPSTREAM.port or (443 if UPSTREAM.scheme == "https" else 80), timeout=600)
        sent_headers = False
        relayed = 0
        failure_kind = "upstream_transport"
        try:
            conn.request(self.command, UPSTREAM.path + self.path, body=body, headers=headers)
            resp = conn.getresponse()
            entry["status"] = resp.status
            sse = "text/event-stream" in (resp.getheader("content-type") or "").lower()
            if (resp.getheader("content-encoding") or "identity").strip().lower() != "identity":
                failure_kind = "unsupported_encoding"
                raise ValueError("upstream ignored identity content encoding")
            failure_kind = "downstream_transport"
            self.send_response(resp.status, resp.reason)
            for k, v in resp.getheaders():
                if k.lower() not in HOP:
                    self.send_header(k, v)
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.end_headers()
            sent_headers = True
            stream = MessageStop()
            while True:
                failure_kind = "upstream_transport"
                chunk = resp.read1(65536)
                if not chunk:
                    break
                relayed += len(chunk)
                failure_kind = "downstream_transport"
                self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                self.wfile.flush()
                if sse and resp.status == 200:
                    failure_kind = "stream_protocol"
                    stream.feed(chunk)
            if sse and resp.status == 200 and not stream.stopped:
                failure_kind = "stream_incomplete"
                raise ConnectionError("event stream ended without message_stop")
            failure_kind = "downstream_transport"
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            entry["result"] = "ok"
        except Exception as error:  # interrupted: make it visible to the client
            entry["result"] = "interrupted" if sent_headers else "failed"
            entry["failure_kind"] = failure_kind
            entry["error"] = f"{type(error).__name__}: {str(error)[:200]}"
            if not sent_headers:
                try:
                    self.send_error(502, "upstream: %s" % type(error).__name__)
                except Exception:
                    pass
            else:
                try:  # no final chunk: the client sees an incomplete response
                    self.connection.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
        finally:
            conn.close()
            self.close_connection = True
            entry["bytes"] = relayed
            entry["seconds"] = round(time.time() - started, 3)
            log(entry)

    do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = do_HEAD = do_CONNECT = do_OPTIONS = do_TRACE = forward


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 8080), Forward).serve_forever()
