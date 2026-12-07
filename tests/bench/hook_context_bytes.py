#!/usr/bin/env python3
"""Measure candidate Cord spans in a host transcript, by kind.

Workshop tool (W3 step 1): a deterministic, literal-marker count over a
Claude Code session transcript (`~/.claude/projects/<dir>/<session>.jsonl`).
Literal markers do not establish host provenance: a user can quote them.
Assistant messages, fenced code and block quotes are excluded; remaining
matches are explicitly unverified candidates, not proven hook delivery.
It measures recorded text, not what entered any one model request:
compaction, caching and the host's own trimming are not visible here, so the
denominator (all text bytes in the transcript) is a cross-compaction
approximation, never a per-request share.

    python3 -B tests/bench/hook_context_bytes.py <transcript.jsonl> [more.jsonl ...]

Prints one JSON object per transcript and a combined one. Nothing is written.
"""
import json
import re
import statistics
import sys

MARKERS = {
    "post_tool": re.compile(r"PostToolUse(?:Failure)?(?::\w*)? hook additional context: cord-plg:"),
    "first_screen": re.compile(r"# Cord (?:PLG handoff projection|task state \(navigation\))"),
    "structure_prompt": re.compile(r"UserPromptSubmit hook additional context: Cord (?:当前任务结构|task structure)"),
    "report_line": re.compile(r"Cord report:[ \t]*$"),
}
SCOPE = ("unverified literal candidate spans in non-assistant transcript text; "
         "not proven hook delivery, tokens, or a per-request model input share")


def spans(text):
    """Line-anchored candidates; blank lines and angle brackets are content.

    End at an actual reminder close, another candidate, or text-block end.
    First screens also have their own snapshot terminator. This deliberately
    reports candidate spans rather than guessing unrecorded delivery metadata.
    """
    active, body, fence = None, [], None
    for line in text.splitlines(keepends=True):
        stripped = line.rstrip('\r\n')
        if stripped.startswith(('```', '~~~')):
            fence = None if fence == stripped[:3] else stripped[:3]
            continue
        if fence or stripped.lstrip().startswith('>'):
            continue
        if stripped == '</system-reminder>' or stripped == '<system-reminder>':
            if active:
                yield active, ''.join(body).rstrip('\r\n')
            active, body = None, []
            continue
        kind = next((k for k, p in MARKERS.items() if p.match(stripped)), None)
        if kind:
            if active:
                yield active, ''.join(body).rstrip('\r\n')
            active, body = kind, []
        if active:
            body.append(line)
            if active == 'report_line' or (active == 'first_screen' and
                    re.search(r'this (?:view is a snapshot|is a snapshot)\.', stripped)):
                yield active, ''.join(body).rstrip('\r\n')
                active, body = None, []
    if active:
        yield active, ''.join(body).rstrip('\r\n')


def texts(value, out):
    if isinstance(value, str):
        out.append(value)
    elif isinstance(value, list):
        for item in value:
            texts(item, out)
    elif isinstance(value, dict):
        for key, item in value.items():
            if key in ("text", "content", "input", "additional_context",
                       "additionalContext", "message", "result"):
                texts(item, out)
    return out


def count(path):
    total = 0
    sizes = {k: [] for k in MARKERS}
    records = 0
    malformed = []
    excluded_assistant = 0
    with open(path, encoding="utf-8") as handle:
        for number, line in enumerate(handle, 1):
            try:
                record = json.loads(line)
            except ValueError:
                malformed.append(number)
                continue
            records += 1
            role = record.get('type') if isinstance(record, dict) else None
            message = record.get('message', {}) if isinstance(record, dict) else {}
            if isinstance(message, dict):
                role = message.get('role', role)
            for text in texts(record, []):
                total += len(text.encode())
                if role == 'assistant':
                    excluded_assistant += 1
                    continue
                for kind, span in spans(text):
                    sizes[kind].append(len(span.encode()))
    return {
        "transcript": path,
        "records": records,
        "parse_status": "incomplete" if malformed else "complete",
        "malformed_lines": malformed,
        "excluded_assistant_text_blocks": excluded_assistant,
        "provenance": "unverified",
        "text_bytes_total": total,
        "kinds": {
            kind: {
                "count": len(v),
                "bytes": sum(v),
                "share_of_transcript": (sum(v) / total) if total else None,
                "median_bytes": int(statistics.median(v)) if v else None,
            }
            for kind, v in sizes.items()
        },
        "scope": SCOPE,
    }


def main(argv):
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    results = [count(p) for p in argv[1:]]
    for r in results:
        print(json.dumps(r, ensure_ascii=False))
    if len(results) > 1:
        total = sum(r["text_bytes_total"] for r in results)
        combined = {"transcripts": len(results), "text_bytes_total": total, "kinds": {},
                    "scope": SCOPE, "provenance": "unverified",
                    "malformed_line_count": sum(len(r["malformed_lines"]) for r in results)}
        for kind in MARKERS:
            n = sum(r["kinds"][kind]["count"] for r in results)
            b = sum(r["kinds"][kind]["bytes"] for r in results)
            combined["kinds"][kind] = {"count": n, "bytes": b,
                                      "share_of_transcript": (b / total) if total else None}
        print(json.dumps(combined, ensure_ascii=False))
    return 1 if any(r['malformed_lines'] for r in results) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
