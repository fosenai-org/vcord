"""Locate the repository's one optional runtime for workshop consumers."""
from pathlib import Path
import sys

location = str(Path(__file__).resolve().parents[2] / "runtime")
if location not in sys.path:
    sys.path.insert(0, location)

# Exact runtime owners imported by the existing delivery producers. The formal
# environment pack has its own artifact inventory; this list pins test sources.
SOURCE_FILES = tuple("runtime/cord_environment/" + name + ".py" for name in (
    "__init__", "execution", "model_proxy", "round_identity", "start_state",
    "cord_task", "feedback_loop", "final_verification", "review_obligation",
    "public_verification", "material")) + ("tests/bench/_runtime.py",)
FLASK_FILES = ("examples/flask_http/__init__.py", "examples/flask_http/observer.py",
               "examples/flask_http/judge.py")
