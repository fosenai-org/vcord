#!/usr/bin/env python3
"""Workshop accounting controls; no model or user transcript required."""
import json
import contextlib
import io
from pathlib import Path
import tempfile
import unittest

import hook_context_bytes as meter


class HookContextBytes(unittest.TestCase):
    def test_multiline_complete_utf8(self):
        body = ('PostToolUse:Bash hook additional context: cord-plg: first\n\n'
                'Recognized verifications: 2\n<unknown>\n中文依据')
        self.assertEqual(list(meter.spans('<system-reminder>\n' + body +
                                         '\n</system-reminder>\nuser prose')),
                         [('post_tool', body)])
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / 'transcript.jsonl'
            path.write_text(json.dumps({'type': 'user', 'message': {'content': body}}) + '\n')
            result = meter.count(str(path))
        self.assertEqual(result['kinds']['post_tool']['bytes'], len(body.encode()))
        self.assertEqual(result['provenance'], 'unverified')

    def test_quotes_and_assistant_not_delivery(self):
        marker = 'PostToolUse:Bash hook additional context: cord-plg: quoted'
        for text in ('Example: ' + marker, '> ' + marker, '```text\n' + marker + '\n```'):
            self.assertEqual(list(meter.spans(text)), [])
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / 'transcript.jsonl'
            path.write_text(json.dumps({'message': {'role': 'assistant', 'content': marker}}))
            result = meter.count(str(path))
        self.assertEqual(result['kinds']['post_tool']['count'], 0)
        self.assertEqual(result['excluded_assistant_text_blocks'], 1)

    def test_adjacent_blocks_and_first_screen_end(self):
        first = '# Cord task state (navigation)\nbody\nthis view is a snapshot.'
        structure = 'UserPromptSubmit hook additional context: Cord 当前任务结构\n\n边界'
        text = first + '\nunrelated\n' + structure + '\nCord report:\nafter'
        self.assertEqual(list(meter.spans(text)),
                         [('first_screen', first), ('structure_prompt', structure),
                          ('report_line', 'Cord report:')])

    def test_bad_json_is_visible_and_fails_cli(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / 'transcript.jsonl'
            path.write_text('{}\n{bad\n')
            result = meter.count(str(path))
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(meter.main(['meter', str(path)]), 1)
        self.assertEqual(result['parse_status'], 'incomplete')
        self.assertEqual(result['malformed_lines'], [2])


if __name__ == '__main__':
    unittest.main()
