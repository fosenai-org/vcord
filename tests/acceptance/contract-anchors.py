#!/usr/bin/env python3
"""Every normative statement in docs/contracts is accounted for.

A paragraph (or table row) that says must / never / refuse carries either
  <!-- check: tests/acceptance/x.sh -->            (the test that judges it)
  <!-- check: tests/eval/y.py :: name -->          (a name inside that test)
  <!-- waiver: why it cannot be judged yet -->
The referenced test must exist, and a named check must appear in its code:
not in a comment, a bare Python literal statement or a shell `: <<WORD` body. A paragraph
of anchors alone judges the last prose paragraph before it in the same section.
contract-anchors.baseline.json records three lists, and the scan must match
each of them:
  unaccounted  paragraphs written before this guard; the list may only shrink
  checked      every check: contract, test, name and the judged paragraph's text
  waived       every waived paragraph, as often as it occurs
Dropping a check, editing or deleting a checked paragraph, turning a check into
a waiver or adding a waiver all fail until the baseline is rewritten, so each
of them shows up as a reviewable diff of that file.

    python3 tests/acceptance/contract-anchors.py            # the check
    python3 tests/acceptance/contract-anchors.py --baseline  # rewrite the lists
"""
from collections import Counter
import ast
import hashlib
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import tokenize
import unittest

ROOT = Path(__file__).resolve().parents[2]
BASELINE = Path(__file__).with_name("contract-anchors.baseline.json")
# Retired by the Owner (2026-09-22 product boundary): not current contracts.
RETIRED = set()
NORMATIVE = re.compile(r"\b(must|never|refuses?|refused)\b", re.I)
CHECK = re.compile(r"<!--\s*check:\s*([^\s:>]+)(?:\s*::\s*([^>]+?))?\s*-->")
WAIVER = re.compile(r"<!--\s*waiver:\s*\S[^>]*-->")
INERT_HEREDOC = re.compile(r"""[ \t]*:[ \t]*<<(-?)[ \t]*(['"])(\w+)\2[ \t]*(?:;[ \t]*)?(?:#.*)?$""")
WORD_START = " \t\n;&|()<>"


def paragraphs(text):
    """Paragraphs, headings and table rows outside code fences, as (line, text)."""
    out, current, start, fence = [], [], 0, False
    for number, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith("```"):
            fence = not fence
            current = []
            continue
        if fence:
            continue
        if not stripped or stripped.startswith(("|", "#")):
            if current:
                out.append((start, " ".join(current)))
                current = []
            if stripped:
                out.append((number, stripped))
            continue
        if not current:
            start = number
        current.append(stripped)
    if current:
        out.append((start, " ".join(current)))
    return out


def digest(text):
    plain = " ".join(re.sub(r"<!--.*?-->", "", text).split())
    return hashlib.sha256(plain.encode("utf-8")).hexdigest()[:16]


def fingerprint(name, text):
    return f"{name}:{digest(text)}"


def python_code(text):
    """Python source without comments and bare literal statements."""
    try:
        lines = text.splitlines(keepends=True)

        def column(line, offset):  # ast counts UTF-8 bytes, tokenize counts characters
            return len(lines[line - 1].encode("utf-8")[:offset].decode("utf-8", "ignore"))
        bare = [((node.lineno, column(node.lineno, node.col_offset)),
                 (node.end_lineno, column(node.end_lineno, node.end_col_offset)))
                for node in ast.walk(ast.parse(text))
                if isinstance(node, ast.Expr) and isinstance(node.value, (ast.Constant, ast.JoinedStr))]
        tokens = tokenize.generate_tokens(io.StringIO(text).readline)
        return " ".join(tok.string for tok in tokens
                        if tok.type != tokenize.COMMENT
                        and not any(start <= tok.start < end for start, end in bare))
    except (SyntaxError, tokenize.TokenError):
        return shell_code(text)


def shell_code(text):
    """Shell source without comments and without the body of a `: <<'WORD'`
    heredoc. A # starts a comment at the start of a word outside quotes; quotes
    span lines, backslash-newline joins lines, and $( ) inside double quotes
    starts unquoted code again."""
    out, index, size = [], 0, len(text)
    quote, frames, previous, line_start = None, [], "\n", True
    while index < size:
        if line_start and quote is None:
            end = text.find("\n", index)
            end = size if end < 0 else end
            inert = INERT_HEREDOC.match(text, index, end)
            if inert:
                strip, word = inert.group(1), inert.group(3)
                index = end
                while index < size:
                    body_end = text.find("\n", index + 1)
                    body_end = size if body_end < 0 else body_end
                    body = text[index + 1:body_end]
                    index = body_end
                    if (body.lstrip("\t") if strip else body) == word:
                        break
                continue
        line_start = False
        char = text[index]
        if char == "\\" and quote != "'":
            if text.startswith("\\\n", index):
                index += 2
                continue
            out.append(text[index:index + 2])
            previous = text[index + 1:index + 2] or char
            index += 2
            continue
        if quote == '"' and text.startswith("$(", index):
            frames.append(['"', 0])
            quote, previous = None, "("
            out.append("$(")
            index += 2
            continue
        if quote:
            if char == quote[-1]:
                quote = None
        elif char == "#" and previous in WORD_START:
            end = text.find("\n", index)
            index = size if end < 0 else end
            continue
        elif text.startswith("$'", index):
            quote = "$'"
            out.append("$'")
            previous, index = "'", index + 2
            continue
        elif text.startswith("$(", index):
            frames.append([None, 0])
            out.append("$(")
            previous, index = "(", index + 2
            continue
        elif char in "'\"":
            quote = char
        elif char == "(" and frames:
            frames[-1][1] += 1
        elif char == ")" and frames:
            if frames[-1][1]:
                frames[-1][1] -= 1
            else:
                quote = frames.pop()[0]
        if char == "\n":
            line_start = True
        out.append(char)
        previous = char
        index += 1
    return "".join(out)


def code(test):
    """The test's code, without comments."""
    text = test.read_text(encoding="utf-8", errors="replace")
    return python_code(text) if test.suffix == ".py" else shell_code(text)


def prose(text):
    return re.sub(r"<!--.*?-->", "", text).strip(" |")


def scan(root=ROOT):
    """Unaccounted paragraphs, broken anchors, checks and waived paragraphs."""
    unaccounted, broken, checked, waived, where = {}, [], Counter(), Counter(), {}
    for path in sorted((root / "docs" / "contracts").glob("*.md")):
        if path.name in RETIRED:
            continue
        statement = None
        for line, text in paragraphs(path.read_text(encoding="utf-8")):
            checks = CHECK.findall(text)
            if text.startswith("#"):
                statement = None
            elif prose(text):
                statement = digest(text)
            if checks and not statement:
                broken.append(f"{path.name}:{line}: anchors with no statement before them in this section")
            for target, name in checks:
                name = name.strip()
                checked[f"{path.name} :: {target}" + (f" :: {name}" if name else "") + f" @ {statement}"] += 1
                test = root / target
                if not target.startswith("tests/") or not test.is_file():
                    broken.append(f"{path.name}:{line}: no such test {target}")
                elif name and name not in code(test):
                    broken.append(f"{path.name}:{line}: {target} has no {name!r} outside comments")
            if WAIVER.search(text):
                key = fingerprint(path.name, text)
                waived[key] += 1
                where[key] = f"{path.name}:{line}: {text[:100]}"
            if NORMATIVE.search(re.sub(r"<!--.*?-->", "", text)) and not checks and not WAIVER.search(text):
                unaccounted[fingerprint(path.name, text)] = f"{path.name}:{line}: {text[:100]}"
    return dict(unaccounted=unaccounted, broken=broken, checked=checked, waived=waived, where=where)


def recorded_checks(baseline):
    return Counter(baseline.get("checked", []))


def differences(found, baseline):
    """What the scan has that the baseline does not, and the reverse."""
    checked = recorded_checks(baseline)
    waived = Counter(baseline.get("waived", []))
    return dict(
        new_unaccounted=sorted(where for key, where in found["unaccounted"].items()
                               if key not in set(baseline["unaccounted"])),
        stale_unaccounted=sorted(set(baseline["unaccounted"]) - set(found["unaccounted"])),
        dropped_checks=sorted((checked - found["checked"]).elements()),
        unrecorded_checks=sorted((found["checked"] - checked).elements()),
        new_waivers=sorted(found["where"][key] for key in (found["waived"] - waived).elements()),
        stale_waivers=sorted((waived - found["waived"]).elements()),
    )


def baseline_for(found):
    return {"note": "unaccounted: paragraphs before the guard, may only shrink; "
                    "checked and waived: the reviewed anchors, rewritten with --baseline",
            "unaccounted": sorted(found["unaccounted"]),
            "checked": sorted(found["checked"].elements()),
            "waived": sorted(found["waived"].elements())}


class ContractAnchors(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.found = scan()
        cls.diff = differences(cls.found, json.loads(BASELINE.read_text()))

    def test_anchors_point_at_real_tests(self):
        self.assertEqual(self.found["broken"], [])

    def test_no_new_unaccounted_statement(self):
        self.assertEqual(self.diff["new_unaccounted"], [],
                         "anchor these with <!-- check: ... --> or <!-- waiver: ... -->")

    def test_baseline_only_shrinks(self):
        self.assertEqual(self.diff["stale_unaccounted"], [],
                         "accounted for (or gone): remove from the baseline with --baseline")

    def test_no_check_dropped(self):
        self.assertEqual(self.diff["dropped_checks"], [],
                         "a check left its contract: a widening, rewrite with --baseline only on review")

    def test_every_check_recorded(self):
        self.assertEqual(self.diff["unrecorded_checks"], [], "record new checks with --baseline")

    def test_no_new_waiver(self):
        self.assertEqual(self.diff["new_waivers"], [],
                         "a waiver is a widening: rewrite with --baseline only on review")

    def test_waivers_recorded(self):
        self.assertEqual(self.diff["stale_waivers"], [], "waiver gone or edited: rewrite with --baseline")

    def test_the_rule_itself(self):
        # A normative paragraph needs an anchor; a checked or waived one does not count.
        sample = "It must refuse.\n\nIt must refuse. <!-- waiver: not observable -->\n\n" \
                 "| a | never | <!-- check: tests/acceptance/gate.py -->\n\nPlain prose.\n"
        normative = [t for _, t in paragraphs(sample) if NORMATIVE.search(re.sub(r"<!--.*?-->", "", t))]
        open_ = [t for t in normative if not CHECK.search(t) and not WAIVER.search(t)]
        self.assertEqual(open_, ["It must refuse."])


class Widenings(unittest.TestCase):
    """Each way of losing a check fails against the recorded baseline."""
    GOOD = "It must refuse. <!-- check: tests/acceptance/guard.sh :: deny_bad -->\n"

    def run_case(self, contract, test="check deny_bad true\n"):
        with tempfile.TemporaryDirectory() as box:
            root = Path(box)
            (root / "docs/contracts").mkdir(parents=True)
            (root / "tests/acceptance").mkdir(parents=True)
            (root / "tests/acceptance/guard.sh").write_text(test)
            (root / "docs/contracts/c.md").write_text(self.GOOD)
            baseline = baseline_for(scan(root))
            (root / "docs/contracts/c.md").write_text(contract)
            found = scan(root)
            return found["broken"], differences(found, baseline)

    def test_unchanged_passes(self):
        broken, diff = self.run_case(self.GOOD)
        self.assertEqual((broken, [k for k, v in diff.items() if v]), ([], []))

    def test_check_replaced_with_waiver(self):
        _, diff = self.run_case("It must refuse. <!-- waiver: later -->\n")
        self.assertTrue(diff["dropped_checks"] and diff["new_waivers"])

    def test_paragraph_removed(self):
        _, diff = self.run_case("Plain prose.\n")
        self.assertTrue(diff["dropped_checks"])

    def test_name_only_in_a_comment(self):
        broken, _ = self.run_case(self.GOOD, test="# deny_bad\ntrue\n")
        self.assertTrue(broken)

    def test_constructed_name_still_counts(self):
        broken, _ = self.run_case(self.GOOD, test="check \"$mode\"_deny_bad true\n")
        self.assertEqual(broken, [])

    def test_name_only_in_a_trailing_comment(self):
        broken, _ = self.run_case(self.GOOD, test="true # deny_bad\n")
        self.assertTrue(broken)

    def test_quoted_hash_is_not_a_comment(self):
        broken, _ = self.run_case(self.GOOD, test="check 'x#deny_bad' true\n")
        self.assertEqual(broken, [])


    def test_prose_removed_anchors_left(self):
        broken, _ = self.run_case("# Section\n\n<!-- check: tests/acceptance/guard.sh :: deny_bad -->\n")
        self.assertTrue(broken)

    def test_anchors_on_a_heading(self):
        broken, _ = self.run_case("# Section <!-- check: tests/acceptance/guard.sh :: deny_bad -->\n")
        self.assertTrue(broken)

    def test_prose_removed_anchors_follow_other_prose(self):
        _, diff = self.run_case("Plain prose.\n\n<!-- check: tests/acceptance/guard.sh :: deny_bad -->\n")
        self.assertTrue(diff["dropped_checks"] and diff["unrecorded_checks"])

    def test_checked_statement_weakened(self):
        _, diff = self.run_case(self.GOOD.replace("must", "may"))
        self.assertTrue(diff["dropped_checks"])

    def test_anchor_paragraph_judges_prose_before_it(self):
        contract = "It must refuse.\n\n<!-- check: tests/acceptance/guard.sh :: deny_bad -->\n"
        self.assertEqual(self.run_case(contract)[1]["dropped_checks"],
                         self.run_case("It must refuse. <!-- check: tests/acceptance/guard.sh :: deny_bad -->\n")[1]["dropped_checks"])

    def test_duplicate_waiver(self):
        waived = "It must wait. <!-- waiver: later -->\n\n"
        with tempfile.TemporaryDirectory() as box:
            root = Path(box)
            (root / "docs/contracts").mkdir(parents=True)
            (root / "docs/contracts/c.md").write_text(waived)
            baseline = baseline_for(scan(root))
            (root / "docs/contracts/c.md").write_text(waived * 2)
            self.assertTrue(differences(scan(root), baseline)["new_waivers"])


class ShellNames(unittest.TestCase):
    def test_comment_after_an_operator(self):
        self.assertNotIn("deny_bad", shell_code("true &&# deny_bad\ntrue|#deny_bad\n"))

    def test_inert_heredoc(self):
        self.assertNotIn("deny_bad", shell_code(": <<'EOF'\ndeny_bad\nEOF\ntrue\n"))
        self.assertIn("after", shell_code(": <<-EOF\n\tdeny_bad\n\tEOF\nafter\n"))

    def test_quote_spans_lines(self):
        self.assertIn("#deny_bad", shell_code('check "first\n #deny_bad" true\n'))

    def test_inert_heredoc_line_may_end_with_comment_or_semicolon(self):
        self.assertNotIn("deny_bad", shell_code(": <<'EOF' # why\ndeny_bad\nEOF\n: <<'EOF';\ndeny_bad\nEOF\n"))

    def test_unquoted_heredoc_is_code(self):
        self.assertIn("deny_bad", shell_code(": <<EOF\n$(check deny_bad)\nEOF\n"))

    def test_ansi_c_quote(self):
        self.assertNotIn("deny_bad", shell_code("printf '%s' $'it\\'s' # deny_bad\n"))

    def test_continuation_joins_a_word(self):
        self.assertIn("deny_bad", shell_code("printf %s abc\\\n#deny_bad\n"))

    def test_comment_inside_quoted_substitution(self):
        self.assertNotIn("deny_bad", shell_code('echo "$(true # deny_bad\n)"\n'))
        self.assertIn("deny_bad", shell_code('echo "$(printf "%s" "#deny_bad")"\n'))

    def test_parameter_forms_are_code(self):
        self.assertIn("deny_bad", shell_code('echo $# ${#x} deny_bad\n'))


class PythonNames(unittest.TestCase):
    def test_comment_and_bare_string_do_not_count(self):
        text = 'pass  # deny_bad\n"""deny_bad"""\n("x"\n "deny_bad")\ncheck("other", True)\n'
        self.assertNotIn("deny_bad", python_code(text))

    def test_bare_fstring_and_bytes_do_not_count(self):
        self.assertNotIn("deny_bad", python_code('f"deny_bad"\nb"deny_bad"\nx = 1\n'))
        self.assertNotIn("deny_bad", python_code('é=1; f"deny_bad"\né=1; b"deny_bad"\n'))

    def test_string_argument_counts(self):
        self.assertIn("deny_bad", python_code('check("deny_bad", True)\n'))


if __name__ == "__main__":
    if sys.argv[1:] == ["--baseline"]:
        found = scan()
        if found["broken"]:
            sys.exit("\n".join(found["broken"]))
        previous = json.loads(BASELINE.read_text()) if BASELINE.exists() else {"unaccounted": []}
        diff = differences(found, previous)
        BASELINE.write_text(json.dumps(baseline_for(found), indent=1) + "\n")
        for label in ("dropped_checks", "new_waivers", "new_unaccounted"):
            for item in diff[label]:
                print(f"widening ({label}): {item}")
        print(f"{len(found['unaccounted'])} unaccounted, {sum(found['checked'].values())} checks, "
              f"{len(found['waived'])} waived paragraphs")
        sys.exit(0)
    unittest.main(verbosity=2)
