"""Test-output predicates only; never a product result authority."""
import json
import re
import sys
from pathlib import Path


def python_result_ok(text, *, allow_darwin_skip=False):
    # Bind to the last unittest report, not an earlier nested helper's count.
    reports = list(re.finditer(r"^Ran (\d+) tests? in [^\n]+", text, re.M))
    if reports:
        last = reports[-1]
        if allow_darwin_skip and sys.platform != "darwin":
            skipped = re.findall(r"^(.+?) \.\.\. skipped '([^']+)'$", text, re.M)
            # unittest changed its verbose test-id rendering across Python versions.
            allowed_ids = {"test_local_evidence_darwin_alias (__main__.GCInventory)",
                           "test_local_evidence_darwin_alias (__main__.GCInventory.test_local_evidence_darwin_alias)"}
            if (len(skipped) == 1 and skipped[0][0] in allowed_ids
                    and skipped[0][1] == "Darwin /private/tmp alias not available in this fixture"
                    and int(last[1]) > 1):
                return re.fullmatch(r"Ran [1-9][0-9]* tests? in [^\n]+\n\nOK \(skipped=1\)\n?",
                                    text[last.start():]) is not None
        return int(last[1]) > 0 and re.fullmatch(
            r"Ran [1-9][0-9]* tests? in [^\n]+\n\nOK\n?", text[last.start():]) is not None
    return re.search(r"(?:^|\n)summary\s+pass=[1-9][0-9]* failed=0\n?$", text) is not None


def installed_result_ok(obj):
    if not isinstance(obj, dict) or obj.get("result") != "pass":
        return False
    checks = obj.get("checks")
    counts = obj.get("counts")
    if counts is not None:
        if not isinstance(counts, dict) or not isinstance(checks, list):
            return False
        if counts != {"pass": len(checks), "failed": 0, "inconclusive": 0}:
            return False
    return (isinstance(checks, list) and bool(checks)
            and all(isinstance(row, dict) and row.get("result") == "pass" for row in checks)
            and obj.get("failed", 0) == 0 and obj.get("inconclusive", 0) == 0)


if __name__ == "__main__":
    try:
        mode, path = sys.argv[1:]
        raw = Path(path).read_text()
        passed = (python_result_ok(raw, allow_darwin_skip=Path(path).name == "test_task6_gc.log") if mode == "python" else
                  installed_result_ok(json.loads(raw)) if mode == "installed" else False)
    except (ValueError, OSError):
        passed = False
    raise SystemExit(0 if passed else 1)
