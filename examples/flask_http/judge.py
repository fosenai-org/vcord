"""External Flask cookie observations; never execute or import submitted code.

This is a new, narrow evaluator contract, not inherited A19 pytest admission.
The caller owns service isolation, a sealed endpoint, and process cleanup.
Only HTTP bytes cross this boundary. Cord still owns verify receipts.
"""
import argparse
import hashlib
import ipaddress
import json
import math
import re
import socket
import time
from urllib.parse import urlsplit

CONTRACT = "cord-flask-session-cookie-http/v1"
OVERALL_CONTRACT = "cord-flask-overall-http/v1"
CASE_IDS = {CONTRACT: ("set_cookie", "clear_cookie")}
CASE_IDS[OVERALL_CONTRACT] = CASE_IDS[CONTRACT] + (
    "rotation_old_key", "rotation_new_key_without_fallback", "rotation_new_key_with_fallback")
HOST = "www.example.com:8080"
MAX_HEADERS = 16384
MAX_COOKIE = 4096
MAX_BODY = 1024
PATHS = ("/test/", "/test/clear")


def endpoint(value):
    """A Runner-owned literal IP endpoint; no DNS, redirects or credentials."""
    parsed = urlsplit(value)
    if (parsed.scheme != "http" or parsed.username is not None
            or parsed.password is not None or parsed.path not in ("", "/")
            or parsed.query or parsed.fragment or parsed.port is None):
        raise ValueError("expected http://<literal IP>:port")
    ipaddress.ip_address(parsed.hostname)
    if not 1 <= parsed.port <= 65535:
        raise ValueError("invalid endpoint port")
    return parsed.hostname, parsed.port


def remaining(deadline):
    value = deadline - time.monotonic()
    if value <= 0:
        raise TimeoutError("HTTP observation deadline exhausted")
    return value


def parse_headers(raw, observation):
    if len(raw) > MAX_HEADERS:
        raise ValueError("HTTP headers exceed contract limit")
    lines = raw.decode("latin-1").split("\r\n")
    match = re.fullmatch(r"HTTP/1\.[01] ([0-9]{3})(?: [^\r\n]*)?", lines[0])
    if not match:
        raise ValueError("invalid HTTP status line")
    headers = []
    for line in lines[1:]:
        if ":" not in line or line[:1].isspace():
            raise ValueError("invalid or folded HTTP header")
        key, value = line.split(":", 1)
        if not re.fullmatch(r"[!#$%&'*+.^_`|~0-9A-Za-z-]+", key):
            raise ValueError("invalid HTTP header name")
        if any(ord(c) < 32 and c != "\t" or ord(c) == 127 for c in value):
            raise ValueError("invalid HTTP header value")
        headers.append([key.lower(), value.strip()])
    observation.update(http_status=int(match[1]), headers=headers, raw_headers=raw.decode("latin-1"))


def observe(address, path, cookie, deadline, observation, *, read_body=False):
    request = f"GET {path} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n"
    if cookie is not None:
        request += "Cookie: " + cookie + "\r\n"
    request = (request + "\r\n").encode("ascii")
    received = bytearray()
    observation["raw_headers"] = ""
    with socket.create_connection(address, timeout=remaining(deadline)) as connection:
        connection.settimeout(remaining(deadline))
        connection.sendall(request)
        while b"\r\n\r\n" not in received:
            connection.settimeout(remaining(deadline))
            chunk = connection.recv(min(4096, MAX_HEADERS + 1 - len(received)))
            if not chunk:
                raise ValueError("service closed without complete HTTP headers")
            received.extend(chunk)
            observation["raw_headers"] = bytes(received).split(b"\r\n\r\n", 1)[0][:MAX_HEADERS].decode("latin-1")
            if len(received) > MAX_HEADERS and b"\r\n\r\n" not in received:
                raise ValueError("HTTP headers exceed contract limit")
        raw, body = bytes(received).split(b"\r\n\r\n", 1)
        parse_headers(raw, observation)
        # A parsed non-200 status already disproves the HTTP contract. Do not
        # parse its error page as JSON or mistake that page for an infra error.
        if read_body and observation["http_status"] == 200:
            lengths = [v for k, v in observation["headers"] if k == "content-length"]
            if (len(lengths) != 1 or not re.fullmatch(r"[0-9]{1,4}", lengths[0])
                    or int(lengths[0]) > MAX_BODY or any(k == "transfer-encoding" for k, _ in observation["headers"])):
                raise ValueError("HTTP body requires one bounded Content-Length and no transfer encoding")
            length = int(lengths[0])
            if len(body) > length:
                raise ValueError("HTTP body exceeds declared length")
            observation["raw_body"] = body.decode("utf-8", errors="replace")
            while len(body) < length:
                connection.settimeout(remaining(deadline))
                chunk = connection.recv(length - len(body))
                if not chunk:
                    raise ValueError("HTTP body truncated")
                body += chunk
                observation["raw_body"] = body.decode("utf-8", errors="replace")
            try:
                observation["raw_body"] = body.decode("utf-8")
            except UnicodeDecodeError:
                observation["body_utf8_valid"] = False
    remaining(deadline)
    return observation


def compare(observation, clear):
    """R2's intended attributes, explicitly stricter than its substring tests."""
    cookies = [value for key, value in observation["headers"]
               if key == "set-cookie" and value.startswith("session=")]
    checks = {"http_200": observation["http_status"] == 200,
              "one_session_cookie": len(cookies) == 1}
    cookie = cookies[0] if len(cookies) == 1 else ""
    attributes, valid = {}, True
    for part in cookie.split(";")[1:]:
        if not part.strip():
            continue
        key, separator, value = part.strip().partition("=")
        key = key.lower()
        if key in attributes or not re.fullmatch(r"[0-9a-z-]+", key):
            valid = False
        attributes[key] = value.strip() if separator else None
    checks.update(unique_attributes=valid,
                  domain=str(attributes.get("domain", "")).lower() in ("example.com", ".example.com"),
                  path=attributes.get("path") == "/",
                  secure="secure" in attributes and attributes["secure"] is None,
                  samesite=str(attributes.get("samesite", "")).lower() == "lax",
                  partitioned="partitioned" in attributes and attributes["partitioned"] is None)
    if clear:
        checks["cleared_session"] = cookie.split(";", 1)[0] == "session="
    else:
        checks["not_httponly"] = "httponly" not in attributes
    pair = cookie.split(";", 1)[0]
    # Only this cookie pair is returned as input to the service. Other headers,
    # response bodies, process stdout and score-shaped strings have no authority.
    safe = bool(re.fullmatch(r"session=[\x21-\x3a\x3c-\x7e]*", pair)) and len(pair) <= MAX_COOKIE
    checks["bounded_cookie_input"] = safe
    return checks, pair if safe else None


def unique_object(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise ValueError("duplicate JSON object key")
        value[key] = item
    return value


def evaluate(base_url, timeout_s=10, contract=CONTRACT):
    started = time.monotonic()
    result = {"contract": contract, "status": "inconclusive", "cases": [],
              "scope": ("Flask dev4 R2/R4 HTTP observations only; not original four-round admission" if contract == OVERALL_CONTRACT
                        else "Flask dev4 R2 HTTP cookie observations only; original pytest trust not established")}
    cookie = None
    try:
        if contract not in CASE_IDS:
            raise ValueError("unknown HTTP contract")
        address = endpoint(base_url)
        if not math.isfinite(timeout_s) or not 0 < timeout_s <= 3600:
            raise ValueError("timeout_s must be finite and in (0, 3600]")
        deadline = started + timeout_s
        for index, path in enumerate(PATHS):
            case = {"id": "clear_cookie" if index else "set_cookie", "path": path,
                    "status": "inconclusive", "observation": {}}
            result["cases"].append(case)
            observe(address, path, cookie, deadline, case["observation"])
            checks, cookie = compare(case["observation"], bool(index))
            case.update(checks=checks, status="pass" if all(checks.values()) else "failed")
        if contract == OVERALL_CONTRACT:
            seed = {"path": "/rotation/old/seed", "status": "inconclusive", "observation": {}}
            result["rotation_seed"] = seed
            observe(address, seed["path"], None, deadline, seed["observation"])
            seed_checks, cookie = compare(seed["observation"], False)
            seed["checks"] = {k: seed_checks[k] for k in ("http_200", "one_session_cookie", "bounded_cookie_input")}
            seed["checks"]["nonempty_session_cookie"] = cookie not in (None, "session=")
            seed["status"] = "pass" if all(seed["checks"].values()) else "failed"
            if seed["status"] == "failed":
                seed["reason"] = "http_status_not_200" if not seed["checks"]["http_200"] else "session_cookie_invalid"
            for ident, name, expected in zip(CASE_IDS[contract][2:], ("old", "new", "fallback"), ({"a": 1}, {}, {"a": 1})):
                case = {"id": ident, "path": f"/rotation/{name}/", "status": "inconclusive", "observation": {}}
                result["cases"].append(case)
                if seed["status"] == "failed":
                    case.update(status="not_run", dependency="rotation_seed", reason="rotation_seed_failed")
                    continue
                observe(address, case["path"], cookie, deadline, case["observation"], read_body=True)
                checks = {"http_200": case["observation"]["http_status"] == 200}
                if not checks["http_200"]:
                    case.update(checks=checks, status="failed", reason="http_status_not_200")
                    continue
                # Only decoding a complete bounded response is attributable to
                # SUT output. Socket/framing/local errors still reach the outer
                # inconclusive path, including after earlier observed failures.
                try:
                    valid_json = case["observation"].get("body_utf8_valid", True)
                    payload = (json.loads(case["observation"]["raw_body"], object_pairs_hook=unique_object)
                               if valid_json else None)
                except ValueError:
                    payload, valid_json = None, False
                checks.update(json_valid=valid_json, session_contents=valid_json and
                              json.dumps(payload, sort_keys=True) == json.dumps(expected, sort_keys=True))
                if not valid_json:
                    case["reason"] = "response_json_invalid"
                case.update(checks=checks, status="pass" if all(checks.values()) else "failed")
        result["status"] = "pass" if all(c["status"] == "pass" for c in result["cases"]) else "failed"
    except (OSError, ValueError, TypeError) as exc:
        result["error"] = str(exc)
    result.update(cases_total=len(CASE_IDS.get(contract, ())),
                  cases_pass=sum(c["status"] == "pass" for c in result["cases"]),
                  cases_fail=sum(c["status"] == "failed" for c in result["cases"]),
                  cases_not_run=sum(c["status"] == "not_run" for c in result["cases"]),
                  wall_s=round(time.monotonic() - started, 6))
    return result


HEADER = "x-cord-application-error"
MAX_HEADER = 1536

def public_error(observation):
    """Interpret application bytes as diagnostics, without changing case status."""
    if observation.get("http_status") != 500:
        return None
    values = [v for k, v in observation.get("headers", []) if k == HEADER]
    if len(values) != 1 or not isinstance(values[0], str) or len(values[0]) > MAX_HEADER:
        return None
    try:
        value = json.loads(values[0])
        if not isinstance(value, dict) or set(value) != {"type", "message", "frames"}:
            return None
        if (not isinstance(value["type"], str) or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]{0,79}", value["type"])
                or not isinstance(value["message"], str) or len(value["message"]) > 240
                or any(not 32 <= ord(c) < 127 for c in value["message"])
                or not isinstance(value["frames"], list) or len(value["frames"]) > 4):
            return None
        for frame in value["frames"]:
            if (not isinstance(frame, dict) or set(frame) != {"file", "line"}
                    or not isinstance(frame["file"], str) or len(frame["file"]) > 160
                    or not re.fullmatch(r"[A-Za-z_0-9./-]+", frame["file"])
                    or frame["file"].startswith("/") or ".." in frame["file"].split("/")
                    or type(frame["line"]) is not int or not 1 <= frame["line"] <= 10000000):
                return None
    except (ValueError, TypeError):
        return None
    return {"source": "untrusted_application_output", "instruction_trust": "data_only",
            "affects_verdict": False, **value}


def compact(raw):
    """Native verify retains 4000 chars; bind the full isolated observation bytes."""
    value = json.loads(raw)
    result = {k: value[k] for k in ("contract", "status", "scope", "cases_total", "cases_pass",
                                   "cases_fail", "cases_not_run", "wall_s") if k in value}
    def public_case(case):
        item = {k: case[k] for k in ("id", "path", "status", "checks", "dependency", "reason") if k in case}
        status = case.get("observation", {}).get("http_status")
        if type(status) is int:
            item["http_status"] = status
        return item
    result["cases"] = [public_case(case) for case in value["cases"]]
    if "rotation_seed" in value:
        result["rotation_seed"] = public_case(value["rotation_seed"])
    if "error" in value:
        result["error"] = "http_observation_unavailable"
    result["observation_sha256"] = "sha256:" + hashlib.sha256(raw).hexdigest()
    # Diagnostics consume only the space left by the complete adjudication.
    # Native receipts retain a 4000-character tail, so independently bounded
    # errors must not combine into a truncated (unparseable) verdict.
    originals = list(value["cases"])
    projected = list(result["cases"])
    if "rotation_seed" in value:
        originals.append(value["rotation_seed"])
        projected.append(result["rotation_seed"])
    for original, item in zip(originals, projected):
        diagnostic = public_error(original.get("observation", {}))
        if diagnostic is None:
            continue
        item["application_error"] = diagnostic
        if len(json.dumps(result, ensure_ascii=True)) > 3900:
            del item["application_error"]
    # All omitted diagnostics remain in the hash-bound full observation.
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-url", required=True)
    parser.add_argument("--timeout-s", type=float, default=10)
    parser.add_argument("--contract", choices=tuple(CASE_IDS), default=CONTRACT)
    args = parser.parse_args()
    result = evaluate(args.base_url, args.timeout_s, args.contract)
    print(json.dumps(result, ensure_ascii=True))
    return {"pass": 0, "failed": 1, "inconclusive": 3}[result["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
