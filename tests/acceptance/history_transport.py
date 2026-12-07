"""Test clients consume every bounded native page with the existing decoder."""
import importlib.util
import json
from pathlib import Path

spec = importlib.util.spec_from_file_location("acceptance_history_decoder",
    Path(__file__).resolve().parents[2] / "runtime/cord_environment/cord_task.py")
decoder = importlib.util.module_from_spec(spec)
spec.loader.exec_module(decoder)


def read_history(fetch, work_id=None, originals=None):
    pages, seen, cursor = [], set(), None
    for _ in range(256):
        value = fetch(cursor)
        if originals is not None:
            with Path(originals).open("a") as stream:
                stream.write(json.dumps({"cursor": cursor, "page": value}) + "\n")
        pages.append(value)
        cursor = value.get("page", {}).get("next_cursor")
        if cursor is None:
            return decoder.assemble_history(pages, work_id)
        if not isinstance(cursor, str) or cursor in seen:
            raise ValueError("repeated or invalid native history cursor")
        seen.add(cursor)
    raise ValueError("history exceeds this fixture's page bound")
