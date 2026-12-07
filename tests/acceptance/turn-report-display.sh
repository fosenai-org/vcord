#!/bin/sh
# W3: explicit delivery-point reports; Stop never requires a marker or expands
# a full report. MessageDisplay records provided text (not display confirmation),
# scoped to the task/session. Replay is exact and read-only; notices are separate.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
BOX=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$(mktemp -d "${TMPDIR:-/tmp}/report-display.XXXXXX")")
trap 'if [ "${bad:-1}" -eq 0 ] && [ "${CORD_PLG_KEEP_TEST_BOX:-0}" != 1 ]; then rm -rf "$BOX"; else printf "# retained fixture: %s\n" "$BOX"; fi' EXIT
PREFIX="$BOX/prefix"; WORK="$BOX/work"; mkdir -p "$PREFIX/home" "$WORK" "$BOX/home-plain" "$BOX/home-registered/.claude"
. "$ROOT/tests/acceptance/lib/prefix.sh"; plg_prefix_bin "$PREFIX"
printf 'kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\ninstall_id=report\n' >"$PREFIX/owner"; plg_prefix_manifest "$PREFIX"
W=$(python3 -c 'import os,sys;print(os.path.realpath(sys.argv[1]))' "$WORK")
git -C "$W" init -q; git -C "$W" config user.email x@y; git -C "$W" config user.name x
printf 'x\n' >"$W/f"; git -C "$W" add -A; git -C "$W" commit -qm base
# A user settings file with Cord's MessageDisplay hook registered (as the installer writes it).
printf '{"hooks":{"MessageDisplay":[{"matcher":"","hooks":[{"type":"command","command":"env CORD_PLG_HOST=claude-code %s/bin/cord-plg-native --prefix %s --mode hook hook message-display","timeout":10}]}]}}\n' "$PREFIX" "$PREFIX" >"$BOX/home-registered/.claude/settings.json"

bad=1
if python3 -B - "$BOX" "$W" <<'PY'
import json, os, subprocess, sys
from pathlib import Path

box, work = map(Path, sys.argv[1:])
prefix = box / 'prefix'
cli = str(prefix / 'bin/cord-plg')
checks = []
base_env = {k: v for k, v in os.environ.items() if not k.startswith('CORD_PLG_')}
base_env.update(CORD_PLG_PREFIX=str(prefix))
registered = dict(base_env, HOME=str(box / 'home-registered'), CORD_PLG_HOST='claude-code')
plain = dict(base_env, HOME=str(box / 'home-plain'))


def check(name, value):
    checks.append(bool(value))
    print(('ok ' if value else 'not ok ') + name, flush=True)


def invoke(args, payload, env):
    p = subprocess.run([cli, *args], cwd=work, env=env, input=json.dumps(payload),
                       text=True, capture_output=True, timeout=25)
    assert p.returncode == 0 and not p.stderr, (args, p.returncode, p.stdout, p.stderr)
    return p.stdout.strip()


def hook(sub, sid, env, **payload):
    return invoke(['hook', sub], dict(session_id=sid, cwd=str(work), **payload), env)


def display(sid, delta, env, final=True):
    out = hook('message-display', sid, env, hook_event_name='MessageDisplay',
               turn_id='t-1', message_id='m-1', index=0, final=final, delta=delta)
    return json.loads(out)['hookSpecificOutput']['displayContent'] if out else None


def mcp(name, args, env):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={}),
                dict(jsonrpc='2.0', id=1, method='tools/call', params=dict(name=name, arguments=args))]
    p = subprocess.run([cli, 'mcp'], cwd=work, env=env, text=True, capture_output=True, timeout=60,
                       input=''.join(json.dumps(m) + '\n' for m in messages))
    return next(json.loads(s)['result'] for s in p.stdout.splitlines() if json.loads(s).get('id') == 1)


def events(sid):
    path = prefix / 'sessions' / sid / 'events.jsonl'
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()] if path.exists() else []


# 1. Without the line: nothing is output and no session or state is created.
before = sorted(p.name for p in prefix.iterdir())
check('no_line_no_output', display('fresh-session', 'Here is the summary.\nAll done.\n', registered) is None)
check('no_line_no_state', sorted(p.name for p in prefix.iterdir()) == before and
      not (prefix / 'sessions' / 'fresh-session').exists())

# 2. A task with an objective, an open obligation and a Chinese instruction.
sid = 'zh-session'
invoke(['start', '--hook'], dict(session_id=sid, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid, registered, hook_event_name='UserPromptSubmit', prompt='把错误信息改得更清楚，并且不要改 tests/。')
saved = mcp('memory_save', dict(workspace=str(work), fields=dict(
    objective='让错误信息更清楚，不改 tests/', constraints=['不要改 tests/'], stage='s',
    unresolved=['写文档说明新的错误信息'], evidenceRefs=[], next='n')), registered)
check('task_saved', not saved.get('isError'))
hook('post-tool', sid, registered, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save',
     tool_use_id='initial-save', tool_input={'fields': {'stage': 's'}}, tool_response=saved['content'][0]['text'])
shown = display(sid, '已完成修改。\n\nCord report：\n', registered)
check('line_replaced_with_report', shown is not None and shown.startswith('已完成修改。\n\n') and
      '**Cord report：任务进展**' in shown and 'Cord report：\n' not in shown)
check('report_has_objective_labelled_as_registered', shown and '任务目标：** 让错误信息更清楚，不改 tests/' in shown)
# R1 (F5): what was delivered and what comes next, claims labelled; what Cord recorded, as facts.
check('report_has_progress_next_and_recorded_result', shown and '本次进展：** s（agent 说明）' in shown and
      '下一步：** n（agent 建议）' in shown and '核对结果：' in shown and '尚无本任务的检查结果' in shown)
check('report_omits_unactionable_totals', shown and '尚未关联检查的要求' not in shown and '义务已关闭' not in shown)
check('report_has_open_item_and_scope_note', shown and '写文档说明新的错误信息' in shown and
      '仅据已登记目标' in shown)
check('report_bold_line_also_replaced', '**Cord report：任务进展**' in (display(sid, '**Cord report:**', registered) or ''))
delivered = [e for e in events(sid) if e.get('kind') == 'report_delivered' and e.get('channel') == 'display']
# R1 (G2): the second display had nothing new to report, so it showed the same report and recorded no second delivery
check('display_delivery_recorded', len(delivered) == 1 and delivered[0]['text'] in shown)

# 3. The reply had the line: Stop asks nothing and does not repeat the report as a notice.
out = hook('stop', sid, registered, hook_event_name='Stop', stop_hook_active=False,
           last_assistant_message='已完成修改。\n\nCord report：')
check('reply_with_line_stop_not_held', not out or 'decision' not in json.loads(out))
check('shown_report_not_repeated_as_notice', not out or 'systemMessage' not in json.loads(out))

# R1 (F3): a verification in this session, then a new session of the same task: its first report
# does not count the earlier session's verification as this turn's.
# A recognised verification of this task, in an earlier session.
sid_ver = 'zh-verify-session'
invoke(['start', '--hook'], dict(session_id=sid_ver, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('post-tool', sid_ver, registered, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='zh-verify-1',
     tool_input={'command': 'python3 -m unittest -q'}, duration_ms=1200,
     tool_response={'stdout': 'Ran 3 tests in 0.01s\n\nOK\n', 'stderr': '', 'exit_code': 0})
check('verifying_session_counts_its_own_verification', '本次记录到 1 次检查执行' in (display(sid_ver, 'Cord report：', registered) or ''))
sid_new = 'zh-session-new'
invoke(['start', '--hook'], dict(session_id=sid_new, cwd=str(work), hook_event_name='SessionStart', source='resume'), registered)
hook('user-prompt', sid_new, registered, hook_event_name='UserPromptSubmit', prompt='继续。')
fresh = display(sid_new, 'Cord report：', registered) or ''
check('new_session_first_report_counts_only_this_session', '本次没有记录到新的检查执行' in fresh and '本任务最近一次检查命令返回成功' in fresh)

# R1 (F4): saved, then only reads, the reply misses the line: ask for the line only, not for another save.
saved_again = mcp('memory_save', dict(workspace=str(work), stage_note='after the check'), registered)
hook('post-tool', sid_new, registered, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save',
     tool_use_id='zh-save-2', tool_input={}, tool_response=saved_again['content'][0]['text'])
hook('post-tool', sid_new, registered, hook_event_name='PostToolUse', tool_name='Read',
     tool_use_id='zh-read-1', tool_input={'file_path': str(work / 'f')}, tool_response={'type': 'text'})
hook('user-prompt', sid_new, registered, hook_event_name='UserPromptSubmit', prompt='看一下文件。')
out = hook('stop', sid_new, registered, hook_event_name='Stop', stop_hook_active=False,
           last_assistant_message='看过了。')
# W3: a Stop never asks for the report line and, with nothing to save, says nothing at all.
check('missing_marker_does_not_block_stop', out == '')

# R1 (G1): a verification receipt whose reference cannot be resolved is not a verified run.
sid_bad = 'zh-unresolved'
invoke(['start', '--hook'], dict(session_id=sid_bad, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
fake = {'kind': 'cord-plg-verify', 'recording': None, 'command': 'go test ./...', 'exit_code': 0, 'output_tail': 'ok pkg'}
hook('post-tool', sid_bad, registered, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__verify',
     tool_use_id='unresolved-1', tool_input={}, tool_response={'structuredContent': fake})
bad = display(sid_bad, 'Cord report：', registered) or ''
check('unresolved_receipt_not_counted_as_verification', '本次没有记录到新的检查执行' in bad and '1 个回执无法核实' in bad)

# R1 (G2): the same message displayed again shows the same report and records no second delivery.
sid_rep = 'zh-repeat'
invoke(['start', '--hook'], dict(session_id=sid_rep, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('post-tool', sid_rep, registered, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='repeat-1',
     tool_input={'command': 'python3 -m unittest -q'}, duration_ms=1200,
     tool_response={'stdout': 'Ran 3 tests in 0.01s\n\nOK\n', 'stderr': '', 'exit_code': 0})
first_show = display(sid_rep, 'Cord report：', registered)
second_show = display(sid_rep, 'Cord report：', registered)
deliveries = [e for e in events(sid_rep) if e.get('kind') == 'report_delivered']
check('redisplay_same_message_same_facts', first_show == second_show and '本次记录到 1 次检查执行' in (second_show or '') and
      len(deliveries) == 1)

# R1 (H2): a redisplay finds the report of that message, not the latest one.
def show(sid, message, work_id=None):
    payload = dict(hook_event_name='MessageDisplay', turn_id='turn-' + message, message_id=message,
                   index=0, final=True, delta='Cord report：')
    if work_id:
        payload['work_id'] = work_id
    out = hook('message-display', sid, registered, **payload)
    return json.loads(out)['hookSpecificOutput']['displayContent'] if out else ''


def bash_test(sid, key, work_id=None):
    extra = dict(work_id=work_id) if work_id else {}
    hook('post-tool', sid, registered, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id=key,
         tool_input={'command': 'python3 -m unittest -q'}, duration_ms=1200,
         tool_response={'stdout': 'Ran 3 tests in 0.01s\n\nOK\n', 'stderr': '', 'exit_code': 0}, **extra)


sid_hist = 'zh-history'
invoke(['start', '--hook'], dict(session_id=sid_hist, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_hist, registered, hook_event_name='UserPromptSubmit', prompt='检查结果。')
bash_test(sid_hist, 'hist-1')
msg_a = show(sid_hist, 'A')
bash_test(sid_hist, 'hist-2')
bash_test(sid_hist, 'hist-3')
msg_b = show(sid_hist, 'B')
check('distinct_messages_have_distinct_reports', '本次记录到 1 次检查执行' in msg_a and '本次记录到 2 次检查执行' in msg_b)
check('redisplay_old_message_shows_its_own_report', show(sid_hist, 'A') == msg_a)
msg_c = show(sid_hist, 'C')
check('new_message_with_nothing_since_counts_nothing', '本次没有记录到新的检查执行' in msg_c)

# R1 (H1, H2): explicit tasks A and B. A's real receipt handed in for B is another task's, and
# a report for B never shows A's report.
work_a, work_b = [json.loads(invoke(['--json', 'start', '--new-task'], {}, registered))['work_id'] for _ in range(2)]
for wid, label in [(work_a, 'Task A'), (work_b, 'Task B')]:
    saved_task = mcp('memory_save', dict(workspace=str(work), work_id=wid, fields=dict(
        objective=label, constraints=[], stage='work', unresolved=[], evidenceRefs=[], next='continue')), registered)
    assert not saved_task.get('isError'), saved_task
ran = mcp('verify', dict(workspace=str(work), work_id=work_a, command='python3 -c "print(123)"', fresh=True), registered)
assert not ran.get('isError'), ran
receipt = ran.get('structuredContent') or json.loads(ran['content'][0]['text'])


def hand_in(sid, wid, key):
    hook('post-tool', sid, registered, hook_event_name='PostToolUse', work_id=wid, tool_name='mcp__cord-memory__verify',
         tool_use_id=key, tool_input={'work_id': wid}, tool_response={'structuredContent': receipt})


sid_conf = 'zh-task-conflict'
invoke(['start', '--hook'], dict(session_id=sid_conf, cwd=str(work), work_id=work_b, hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_conf, registered, hook_event_name='UserPromptSubmit', work_id=work_b, prompt='只检查任务B。')
hand_in(sid_conf, work_b, 'conflict-1')
conflict = show(sid_conf, 'conflict', work_b)
check('other_task_receipt_not_counted_as_verification', '本次没有记录到新的检查执行' in conflict and
      '1 个回执属于其他任务' in conflict)
sid_own = 'zh-task-own'
invoke(['start', '--hook'], dict(session_id=sid_own, cwd=str(work), work_id=work_a, hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_own, registered, hook_event_name='UserPromptSubmit', work_id=work_a, prompt='检查任务A。')
hand_in(sid_own, work_a, 'own-1')
hand_in(sid_own, work_a, 'own-2')
own = show(sid_own, 'own', work_a)
check('own_task_receipt_counted_once', '本次记录到 1 次检查执行' in own and '属于其他任务' not in own)

sid_switch = 'zh-task-switch'
invoke(['start', '--hook'], dict(session_id=sid_switch, cwd=str(work), work_id=work_a, hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_switch, registered, hook_event_name='UserPromptSubmit', work_id=work_a, prompt='先看任务A，再看任务B。')
view_a = show(sid_switch, 'task-A', work_a)
view_b = show(sid_switch, 'task-B', work_b)
check('task_switch_shows_that_tasks_report', 'Task A' in view_a and 'Task B' in view_b and 'Task A' not in view_b)
check('task_switch_redisplay_keeps_each_report', show(sid_switch, 'task-A', work_a) == view_a)
bash_test(sid_switch, 'switch-b', work_b)
check('task_b_events_not_counted_for_task_a', '本次没有记录到新的检查执行' in show(sid_switch, 'task-A2', work_a) and
      '本次记录到 1 次检查执行' in show(sid_switch, 'task-B2', work_b))

# R1: a background-task notification the host submits as a prompt is not an instruction:
# it does not ask for the line again, and the report keeps the user's language.
sid_note = 'zh-notification'
invoke(['start', '--hook'], dict(session_id=sid_note, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_note, registered, hook_event_name='UserPromptSubmit', prompt='跑一下试验。')
asked = hook('stop', sid_note, registered, hook_event_name='Stop', stop_hook_active=False,
             last_assistant_message='在跑。')
check('instruction_without_marker_not_blocked', asked == '')
hook('user-prompt', sid_note, registered, hook_event_name='UserPromptSubmit',
     prompt='<task-notification>\n<task-id>b1</task-id>\n<summary>Monitor event: "trial progress"</summary>\n</task-notification>')
again = hook('stop', sid_note, registered, hook_event_name='Stop', stop_hook_active=False,
             last_assistant_message='第 2 个样本跑完了。')
check('notification_does_not_ask_for_line_again', not again or 'decision' not in json.loads(again))
check('notification_kept_as_its_own_kind', [e['kind'] for e in events(sid_note) if e['kind'] in ('prompt', 'host_notification')]
      == ['prompt', 'host_notification'])
check('report_keeps_user_language_after_notification', '**Cord report：任务进展**' in show(sid_note, 'note'))

# R1: the line was in the reply but no display ran (a timed-out hook): the Stop
# notice is the same user report, in the user's language, not the old notice.
sid_fb = 'zh-fallback'
invoke(['start', '--hook'], dict(session_id=sid_fb, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_fb, registered, hook_event_name='UserPromptSubmit', prompt='检查一下。')
bash_test(sid_fb, 'fb-1')
fb = hook('stop', sid_fb, registered, hook_event_name='Stop', stop_hook_active=False,
          last_assistant_message='查完了。\nCord report:')
# W3: a display that did not happen is not reported again by Stop (the save
# hold for the unsaved tool call is unrelated and stays).
check('undisplayed_marker_gets_no_stop_fallback', not fb or ('systemMessage' not in json.loads(fb) and 'Cord report' not in fb))

# 4. A new instruction answered without the line, hook registered: held once for the line.
sid2 = 'zh-session-2'
invoke(['start', '--hook'], dict(session_id=sid2, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid2, registered, hook_event_name='UserPromptSubmit', prompt='再检查一遍文档。')
hook('post-tool', sid2, registered, hook_event_name='PostToolUse', tool_name='Edit', tool_use_id='edit-unsaved',
     tool_input={'file_path': str(work / 'f')}, tool_response={'ok': True})
out = json.loads(hook('stop', sid2, registered, hook_event_name='Stop', stop_hook_active=False,
                      last_assistant_message='文档已检查。'))
# W3: no marker request, but an unsaved change still holds the turn once for the save.
check('missing_marker_does_not_bypass_required_save', out.get('decision') == 'block' and 'memory_save' in out.get('reason', '')
      and 'Cord report' not in out.get('reason', ''))
again = hook('stop', sid2, registered, hook_event_name='Stop', stop_hook_active=True,
             last_assistant_message='文档已检查。')
check('continued_stop_not_held', not again or 'decision' not in json.loads(again))

# 5. Not registered: nothing renders the line, so Stop never asks for it.
sid3 = 'plain-session'
invoke(['start', '--hook'], dict(session_id=sid3, cwd=str(work), hook_event_name='SessionStart', source='startup'), plain)
hook('user-prompt', sid3, plain, hook_event_name='UserPromptSubmit', prompt='Check the docs again.')
out = hook('stop', sid3, plain, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='Docs checked.')
check('unregistered_never_asks_for_line', not out or 'Cord report:' not in json.loads(out).get('reason', ''))

# 6. An English instruction gets an English report.
shown = display(sid3, 'Done.\nCord report:', plain)
check('english_report_for_english_instruction', shown and '**Cord report: task update**' in shown and
      'Based on the recorded goal' in shown)


# User-view regression controls: the six questions refer to the user's task,
# not to Cord as a product or arbitrary positions in a historical to-do list.
wid = json.loads(invoke(['--json', 'start', '--new-task'], {}, registered))['work_id']
rsid = 'report-user-outcomes'
invoke(['start', '--hook'], dict(session_id=rsid, cwd=str(work), work_id=wid,
       hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', rsid, registered, hook_event_name='UserPromptSubmit', work_id=wid,
     prompt='完成预约系统的取消流程，保留旧客户兼容性。')
old = ['历史责任 %02d：以后仍需核对。' % i for i in range(29)]
long_goal = '上线预约系统。' + '保留客户预约记录和取消历史。' * 25 + '未经用户同意不得删除旧记录。'
seed = mcp('memory_save', dict(workspace=str(work), work_id=wid, fields=dict(
    objective=long_goal, stage='此前已交付预约创建；效果仍待验证。', constraints=[],
    unresolved=old + ['完成预约创建'], evidenceRefs=[], next='核对取消流程，再决定发布。')), registered)
assert not seed.get('isError'), seed
baseline = show(rsid, 'baseline', wid)
check('user_goal_not_generic_and_trailing_condition_preserved', long_goal in baseline and 'K1' not in baseline and
      '未经用户同意不得删除旧记录。' in baseline)
check('old_stage_not_presented_as_current_progress', '本次进展：** 未记录新的进展说明' in baseline and
      '此前进展：** 此前已交付预约创建' in baseline)
check('large_old_list_not_dumped_or_deleted', '历史责任 00' not in baseline and '另有 27 项责任仍保留' in baseline)
check('newest_open_items_named_when_none_new', '完成预约创建' in baseline and '历史责任 28' in baseline and '历史责任 27' in baseline)
check('missing_decision_not_inferred_from_no_conflict', '待确认' not in baseline and '无需决定' not in baseline)
long_progress = '取消预约接口已经实现；' * 30 + '尚未验收，不能发布。'
new = mcp('memory_save', dict(workspace=str(work), work_id=wid, stage_note=long_progress,
    unresolved_add=['取消后释放时段尚未验证'], unresolved_done=[dict(text='完成预约创建',
        evidence=dict(locator='f', note='creation delivery fixture'))], next='先验证时段释放。'), registered)
assert not new.get('isError'), new
hook('post-tool', rsid, registered, hook_event_name='PostToolUse', work_id=wid,
     tool_name='mcp__cord-memory__memory_save', tool_use_id='report-progress-save',
     tool_input={'stage_note': long_progress}, tool_response=new['content'][0]['text'])
current = show(rsid, 'current', wid)
check('observed_save_progress_and_condition_not_cut', '本次进展：** ' + long_progress in current and
      '尚未验收，不能发布。' in current)
check('named_delivery_and_current_open_responsibility', '累计进展：** 本次关闭：完成预约创建' in current and
      '取消后释放时段尚未验证' in current and '29 项责任仍保留' in current)
again = show(rsid, 'later', wid)
check('progress_not_repeated_as_new', '本次进展：** 未记录新的进展说明' in again and '此前进展：** ' in again)
check('history_closures_counted_not_named', '累计关闭 1 项' in again and '本次关闭' not in again and
      '完成预约创建' not in again)
check('no_raw_command_or_internal_status_dump', 'env |' not in current and '48 requirement' not in current and
      'memory_start' not in current and '整体目标已达成' in current)  # explicitly negated
# A refused save may mention a real old capsule. It is not current progress.
hook('post-tool', rsid, registered, hook_event_name='PostToolUseFailure', work_id=wid,
     tool_name='mcp__cord-memory__memory_save', tool_use_id='failed-progress',
     tool_input={'stage_note': 'pretend complete'}, error='refused', tool_response=new['content'][0]['text'])
refused = show(rsid, 'refused-progress', wid)
check('failed_save_not_new_progress', '本次进展：** 未记录新的进展说明' in refused and 'pretend complete' not in refused)
# A normal concise task produces a reviewable example without a new report form.
example_id = json.loads(invoke(['--json', 'start', '--new-task'], {}, registered))['work_id']
example = mcp('memory_save', dict(workspace=str(work), work_id=example_id, fields=dict(
    objective='上线预约系统，让客户自行预约，避免时段冲突。', constraints=['保留旧客户的预约记录'],
    stage='预约创建已实现；取消后释放时段仍待验证。', unresolved=['验证取消后释放时段'],
    evidenceRefs=[], next='先验证时段释放，再准备部署。')), registered)
hook('post-tool', rsid, registered, hook_event_name='PostToolUse', work_id=example_id,
     tool_name='mcp__cord-memory__memory_save', tool_use_id='example-save',
     tool_input={'fields': {'stage': '预约创建已实现；取消后释放时段仍待验证。'}}, tool_response=example['content'][0]['text'])
example_shown = show(rsid, 'example', example_id)
(box / 'user-report-example-normal.md').write_text(example_shown)
check('ordinary_report_within_readability_target', len(example_shown) <= 650 and '预约系统' in example_shown)
# Duplicate placeholders within one host batch expand once. Reprocessing an
# already expanded batch does not append another report.
raw = hook('message-display', rsid, registered, work_id=wid, hook_event_name='MessageDisplay',
           turn_id='dup-turn', message_id='dup-message', index=0, final=True,
           delta='运行中。\nCord report:\n\nCord report：\n')
dedup = json.loads(raw)['hookSpecificOutput']['displayContent']
check('duplicate_placeholders_expand_once', dedup.count('**Cord report：任务进展**') == 1)
raw = hook('message-display', rsid, registered, work_id=wid, hook_event_name='MessageDisplay',
           turn_id='dup-turn', message_id='dup-message', index=0, final=True, delta=dedup + '\nCord report:')
check('expanded_batch_with_marker_not_expanded_twice', json.loads(raw)['hookSpecificOutput']['displayContent'].count('**Cord report：任务进展**') == 1)
before = len(events(rsid))
partial = hook('message-display', rsid, registered, work_id=wid, hook_event_name='MessageDisplay',
               turn_id='stream-turn', message_id='stream-message', index=0, final=False, delta='Cord report:')
check('partial_stream_marker_has_no_delivery', not partial and len(events(rsid)) == before)
final = hook('message-display', rsid, registered, work_id=wid, hook_event_name='MessageDisplay',
             turn_id='stream-turn', message_id='stream-message', index=0, final=True, delta='Cord report:')
check('final_stream_marker_delivers', '**Cord report：任务进展**' in json.loads(final)['hookSpecificOutput']['displayContent'])
# Saved examples support human review; they are synthetic, not LIVE evidence.
(box / 'user-report-example-zh.md').write_text(current)
(box / 'user-report-example-en.md').write_text(shown)

# Portable MCP delivery: another host never inherits Claude's display support.
def instructions(env):
    raw = invoke(['mcp'], dict(jsonrpc='2.0', id=1, method='initialize', params={}), env)
    return json.loads(raw)['result']['instructions']

codex = dict(registered, CORD_PLG_HOST='codex')
unknown = dict(registered); unknown.pop('CORD_PLG_HOST', None)
check('codex_instructions_require_body_not_placeholder', 'user_report.text' in instructions(codex))
check('unknown_host_with_claude_settings_uses_body', 'user_report.text' in instructions(unknown))
check('registered_current_claude_can_use_display', 'the display hook expands it' in instructions(registered))
check('claude_without_display_gets_body', 'user_report.text' in instructions(dict(plain, CORD_PLG_HOST='claude-code')))
check('mcp_instructions_no_longer_demand_marker', all('Ordinary turns carry no report' in instructions(e) and 'delivery point' in instructions(e)
      for e in (registered, codex, unknown)))
portable_id = mcp('memory_start', dict(workspace=str(work), new_task=True), codex)['structuredContent']['work_id']
portable_args = dict(workspace=str(work), work_id=portable_id, report=True, fields=dict(
    objective='完成预约创建和取消', constraints=['不要改 tests/'], stage='预约创建已经实现，取消仍未验证。',
    unresolved=['检查取消后是否释放时段'], evidenceRefs=[], next='检查取消操作。'))
full = mcp('memory_save', portable_args, codex)['structuredContent']
compact = mcp('memory_save', portable_args, dict(codex, CORD_PLG_MCP_DETAIL='compact'))['structuredContent']
body = full['user_report']['text']
# Execute exactly the advertised command for an explicit task; do not repair it
# in the test by adding the task id that the product forgot to emit.
import shlex
retrieval_args = shlex.split(full['user_report']['retrieve'])[1:]
retrieved_explicit = subprocess.run([cli, *retrieval_args], cwd=work, env=codex, text=True, capture_output=True)
check('explicit_task_retrieve_command_is_executable', retrieved_explicit.returncode == 0 and
      json.loads(retrieved_explicit.stdout).get('text') == body)

check('portable_save_has_real_user_report', '**Cord report：任务进展**' in body and
      '预约创建已经实现，取消仍未验证。' in body and '本次进展：' in body)
check('portable_report_keeps_task_and_snapshot', full['user_report']['work_id'] == portable_id and
      full['user_report']['workspace'] == str(work) and
      full['user_report']['capsule_sha256'] == full['capsule_sha256'])
import hashlib
check('portable_report_digest_matches_body', full['user_report']['text_sha256'] ==
      'sha256:' + hashlib.sha256(body.encode()).hexdigest())
check('compact_preserves_full_user_report_text', compact['user_report']['text'] == body)
check('tool_delivery_does_not_claim_user_saw_report', full['user_report']['delivery'] == 'provided_to_agent' and
      not any(e['kind'] == 'report_delivered' and e.get('work_id') == portable_id
              for sid in ['zh-session', 'zh-fallback'] for e in events(sid)))
other_id = mcp('memory_start', dict(workspace=str(work), new_task=True), codex)['structuredContent']['work_id']
other = mcp('memory_save', dict(workspace=str(work), work_id=other_id, report=True,
            fields=dict(objective='另一个任务', stage='尚未实施')), codex)['structuredContent']['user_report']
check('portable_reports_do_not_cross_tasks', other['work_id'] == other_id and '完成预约创建和取消' not in other['text'])
refused = mcp('memory_save', dict(workspace=str(work), work_id='wrong', stage_note='不应保存'), codex)
check('refused_save_does_not_claim_report_delivery', refused.get('isError') and
      'user_report' not in refused.get('structuredContent', {}))
# A host with final-message observation suppresses the duplicate notification
# only for the exact current task report, not a title or another task's body.
psid = 'portable-final'
invoke(['start', '--hook'], dict(session_id=psid, cwd=str(work), work_id=portable_id,
    hook_event_name='SessionStart', source='startup'), codex)
out = hook('stop', psid, codex, work_id=portable_id, hook_event_name='Stop',
           stop_hook_active=False, last_assistant_message='本轮结束。\n' + body)
check('copied_body_is_not_notified_again', not out or 'systemMessage' not in json.loads(out))
check('final_text_observation_records_same_task', any(e['kind']=='report_delivered' and
      e.get('channel')=='assistant' and e.get('work_id')==portable_id for e in events(psid)))
(box / 'portable-report-example.md').write_text(body)


# W3 report delivery: range, retrieval, legacy records, projection loss, isolation, generation.
import re, shutil, hashlib as _h
sid_sc = 'zh-scope'
invoke(['start', '--hook'], dict(session_id=sid_sc, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_sc, registered, hook_event_name='UserPromptSubmit', prompt='检查范围。')
bash_test(sid_sc, 'sc-1'); bash_test(sid_sc, 'sc-2')
s1 = show(sid_sc, 'S1')
ev = [e for e in events(sid_sc) if e.get('kind') == 'report_delivered']
check('marker_expands_with_scope_and_unconfirmed_note', '范围：本会话事件' in s1 and '显示未确认' in s1 and '重取这份报告：`cord-plg --json memory report --report-id sha256:' in s1
      and '本次记录到 2 次检查执行' in s1)
check('display_record_before_output_is_not_confirmation', len(ev) == 1 and ev[0].get('level') == 'provided' and ev[0]['channel'] == 'display'
      and 'displayed' not in ev[0] and ev[0]['scope']['start'] == 0 and ev[0]['text'] in s1)
# the digested text excludes the retrieval line; the retrieve command names the id
first_id = ev[0]['report_sha256']
current_report = json.loads(invoke(['--json', 'memory', 'report'], {}, registered))
check('display_scope_binds_verified_capsule', isinstance(ev[0]['scope'].get('capsule_sha256'), str) and
      ev[0]['scope']['capsule_sha256'] == current_report['work']['capsule_sha256'])

check('report_id_is_digest_of_delivered_text', first_id == 'sha256:' + _h.sha256(ev[0]['text'].encode()).hexdigest() and first_id in ev[0]['retrieve'])
hook('user-prompt', sid_sc, registered, hook_event_name='UserPromptSubmit', prompt='再来。')
bash_test(sid_sc, 'sc-3'); bash_test(sid_sc, 'sc-4')
plain_report = invoke(['--json', 'memory', 'report'], {}, registered)   # read-only query
s2 = show(sid_sc, 'S2')
ev = [e for e in events(sid_sc) if e.get('kind') == 'report_delivered']
check('scope_covers_all_progress_since_last_provided', len(ev) == 2 and ev[1]['scope']['start'] == events(sid_sc).index(ev[0]) + 1
      and '本次记录到 2 次检查执行' in s2 and ev[1]['scope']['previous']['report_sha256'] == first_id)
check('query_does_not_advance_provided_cursor', json.loads(plain_report).get('result') and
      not any(e.get('kind') == 'report_delivered' and e.get('channel') not in ('display', 'assistant') for e in events(sid_sc)))
check('report_body_and_event_range_share_snapshot', events(sid_sc).index(ev[1]) == ev[1]['scope']['end'])
# retrieval: run the command the receipt names
cmd = ev[1]['retrieve'].split()
got = json.loads(invoke(cmd[1:], {}, registered))
check('retrieve_command_from_receipt_returns_verbatim_text', got.get('result') == 'pass' and got['text'] == ev[1]['text']
      and got['scope'] == ev[1]['scope'] and got['read_only'] is True)
check('retrieval_does_not_record', len([e for e in events(sid_sc) if e.get('kind') == 'report_delivered']) == 2)
wrong = subprocess.run([cli, '--json', 'memory', 'report', '--report-id', 'sha256:' + '0' * 64], cwd=work, env=registered, text=True, capture_output=True)
check('retrieve_wrong_id_refused', wrong.returncode != 0 and 'report_not_found' in wrong.stdout + wrong.stderr)
other_task = subprocess.run([cli, '--json', '--work-id', work_b, 'memory', 'report', '--report-id', first_id], cwd=work, env=registered, text=True, capture_output=True)
check('retrieve_other_task_refused', other_task.returncode != 0 and 'report_task_mismatch' in other_task.stdout + other_task.stderr)
# a legacy (v1) record: text only, no scope → retrievable with scope legacy_unknown; the next report says its start is imprecise
legacy_text = '旧格式报告正文'
legacy_id = 'sha256:' + _h.sha256(legacy_text.encode()).hexdigest()
with (prefix / 'sessions' / sid_sc / 'events.jsonl').open('a') as handle:
    handle.write(json.dumps({'kind': 'report_delivered', 'channel': 'display', 'sha256': legacy_id, 'bytes': len(legacy_text.encode()),
                             'text': legacy_text, 'ts': '2026-10-01T00:00:00Z'}, ensure_ascii=False) + '\n')
legacy = json.loads(invoke(['--json', 'memory', 'report', '--report-id', legacy_id, '--session', sid_sc], {}, registered))
check('retrieve_legacy_event_marks_scope_unknown', legacy.get('text') == legacy_text and legacy.get('scope') == 'legacy_unknown')
s3 = show(sid_sc, 'S3')
check('legacy_report_events_do_not_gain_new_scope', '起点不精确' in s3)
# projection loss: hook-state gone → the range is rebuilt from the log, nothing assumed delivered
for state_file in (prefix / 'hook-state').glob(sid_sc + '*.json'):
    state_file.unlink()
bash_test(sid_sc, 'sc-5')
s4 = show(sid_sc, 'S4')
ev4 = [e for e in events(sid_sc) if e.get('kind') == 'report_delivered'][-1]
check('corrupt_report_state_does_not_skip_progress', '本次记录到 1 次检查执行' in s4 and ev4['scope']['previous'] is not None)
# Failed journal publication must not advance the projection or advertise an
# unrecorded report as retrievable. Inject only the append failure, then restore
# the exact original journal and retry through MessageDisplay.
record_path = prefix / 'sessions' / sid_sc / 'events.jsonl'
original_mode = record_path.stat().st_mode & 0o777
state_before = {p.name: p.read_bytes() for p in (prefix / 'hook-state').glob(sid_sc + '*.json')}
record_path.chmod(0o444)
try:
    fault = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
        input=json.dumps(dict(session_id=sid_sc, cwd=str(work), hook_event_name='MessageDisplay',
            turn_id='fault-turn', message_id='fault-message', final=True, delta='Cord report:')),
        text=True, capture_output=True, timeout=25)
    state_after = {p.name: p.read_bytes() for p in (prefix / 'hook-state').glob(sid_sc + '*.json')}
    check('record_failure_does_not_advance_cursor', state_before == state_after and
          'report record' in fault.stderr and 'report-id sha256:' not in fault.stdout)
finally:
    record_path.chmod(original_mode)
after_fault = show(sid_sc, 'S5-after-record-failure')
new_provision = [e for e in events(sid_sc) if e.get('kind') == 'report_delivered'][-1]
check('record_failure_retry_uses_previous_provision', new_provision['scope']['previous']['report_sha256'] == ev4['report_sha256'])
# isolation: another session of the same task starts its own range; task B's range is untouched by A
sid_sc2 = 'zh-scope-2'
invoke(['start', '--hook'], dict(session_id=sid_sc2, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
s_other = show(sid_sc2, 'O1')
ev_other = [e for e in events(sid_sc2) if e.get('kind') == 'report_delivered']
check('report_scope_isolated_between_sessions', '本会话首次提供' in s_other and ev_other and ev_other[0]['scope']['previous'] is None)
show(sid_switch, 'task-A3', work_a)
b_first = [e for e in events(sid_switch) if e.get('kind') == 'report_delivered' and e.get('work_id') == work_b]
check('task_a_delivery_leaves_task_b_cursor', b_first and b_first[0]['scope']['previous'] is None)
# notices: a refused save is said once; A/B/A interleaving does not repeat the same instance
sid_nt = 'zh-notice'
invoke(['start', '--hook'], dict(session_id=sid_nt, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_nt, registered, hook_event_name='UserPromptSubmit', prompt='保存。')
def refused_save(sid, call, payload):
    out = subprocess.run([cli, '--json', 'memory', 'save', '--merge'], cwd=work, env=registered, input=payload, text=True, capture_output=True)
    hook('post-tool', sid, registered, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id=call,
         tool_input={'command': 'cord-plg --json memory save --merge'},
         tool_response={'stdout': out.stdout, 'stderr': out.stderr, 'exit_code': out.returncode})
refused_save(sid_nt, 'nt-1', 'not json')
n1 = hook('stop', sid_nt, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='好。')
n2 = hook('stop', sid_nt, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='好。')
refused_save(sid_nt, 'nt-2', 'still not json')
# Deterministic replay of the CI same-second sequence. The real post-tool
# journal keeps request_id, not tool_use_id; two requests must remain distinct
# even when their wall timestamps coincide. Keep their original order/ids.
nt_path = prefix / 'sessions' / sid_nt / 'events.jsonl'
nt_events = events(sid_nt)
first_refusal = next(e for e in nt_events if e.get('save') and e.get('save_accepted') is False)
for e in nt_events:
    if e.get('save') and e.get('save_accepted') is False:
        e['ts'] = first_refusal['ts']
nt_path.write_text(''.join(json.dumps(e, ensure_ascii=False) + '\n' for e in nt_events))
n3 = hook('stop', sid_nt, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='好。')
notices = [e for e in events(sid_nt) if e.get('kind') == 'notice']
check('notice_identity_handles_interleaving_and_recurrence', '被拒绝（fields_json_invalid）' in json.loads(n1 or '{}').get('systemMessage', '') and n2 == ''
      and '被拒绝' in json.loads(n3 or '{}').get('systemMessage', '') and len(notices) == 2 and notices[0]['instance'] != notices[1]['instance'])
# Already-announced instances stay announced, even after a later instance of
# the same error. A map holding only the most recent instance oscillates here.
notice_count = len([e for e in events(sid_nt) if e.get('kind') == 'notice'])
repeated_stops = [hook('stop', sid_nt, registered, hook_event_name='Stop', stop_hook_active=False,
                       last_assistant_message='好。') for _ in range(3)]
check('notice_instances_do_not_oscillate', all(not o for o in repeated_stops) and
      len([e for e in events(sid_nt) if e.get('kind') == 'notice']) == notice_count)
# Recovery before the user-facing Stop: the successful save is observed by
# this very host session, so an earlier refusal must not claim it is unsaved.
hook('user-prompt', sid_nt, registered, hook_event_name='UserPromptSubmit', prompt='修正后再保存。')
refused_save(sid_nt, 'nt-recover-fail', 'still bad')
fixed_save = mcp('memory_save', dict(workspace=str(work), stage_note='recovered notice control'), registered)
check('recovery_save_positive_control', not fixed_save.get('isError') and fixed_save['structuredContent']['result'] == 'pass')
hook('post-tool', sid_nt, registered, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save',
     tool_use_id='nt-recover-pass', tool_input={'stage_note':'recovered notice control'}, tool_response=fixed_save)
after_recovery = hook('stop', sid_nt, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='已保存。')
check('recovered_save_not_reported_as_unsaved', '工作尚未保存' not in after_recovery and 'work is not saved' not in after_recovery)
# a refusal another session (or a bare shell) produced is not this session's notice
subprocess.run([cli, '--json', 'memory', 'save', '--merge'], cwd=work, env=registered, input='nobody observed this', text=True, capture_output=True)
sid_nt2 = 'zh-notice-2'
invoke(['start', '--hook'], dict(session_id=sid_nt2, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_nt2, registered, hook_event_name='UserPromptSubmit', prompt='看看。')
check('other_sessions_refusal_is_not_noticed_here', hook('stop', sid_nt2, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='好。') == '')
# ordinary saves: three stops, no full report anywhere
sid_q = 'zh-quiet'
invoke(['start', '--hook'], dict(session_id=sid_q, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
quiet_out = []
for i in range(3):
    saved_q = mcp('memory_save', dict(workspace=str(work), stage_note='quiet %d' % i), registered)
    hook('post-tool', sid_q, registered, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save',
         tool_use_id='quiet-%d' % i, tool_input={}, tool_response=saved_q['content'][0]['text'])
    quiet_out.append(hook('stop', sid_q, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='存了。'))
check('ordinary_saves_stop_without_full_report', all(o == '' for o in quiet_out) and
      not [e for e in events(sid_q) if e.get('kind') == 'report_delivered'])
# Block 4 (real host): two declared saves in one range both reach the report;
# a later save overwrites the stage field, not the progress it reported.
sid_two = 'zh-two-saves'
invoke(['start', '--hook'], dict(session_id=sid_two, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_two, registered, hook_event_name='UserPromptSubmit', prompt='分两步做完再报告。')
for i, stage in enumerate(['第一步：两轮中途回复已检查', '第二步：报告后跑了两次检查']):
    saved_two = mcp('memory_save', dict(workspace=str(work), stage_note=stage), registered)
    hook('post-tool', sid_two, registered, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save',
         tool_use_id='two-%d' % i, tool_input={'stage_note': stage}, tool_response=saved_two['content'][0]['text'])
two_report = show(sid_two, 'TWO')
check('report_lists_every_declared_save_in_range', '1) 第一步：两轮中途回复已检查' in two_report and '2) 第二步：报告后跑了两次检查' in two_report)
# N6 (X11/X18): a save made through Bash carries its stage in stdin, not in the
# tool input. It counts as this range's progress when the saved capsule
# declared the stage; an inherited stage, a refused save or another task's
# save does not.
sid_bash = 'zh-bash-save'
invoke(['start', '--hook'], dict(session_id=sid_bash, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_bash, registered, hook_event_name='UserPromptSubmit', prompt='用命令行保存进展。')
def bash_save(sid, key, body, work_id=None):
    args = [cli, '--json', *(['--work-id', work_id] if work_id else []), 'memory', 'save', '--merge']
    out = subprocess.run(args, cwd=work, env=registered, input=body, text=True, capture_output=True)
    command = 'cord-plg --json memory save --merge <<\'EOF\'\n' + body + '\nEOF'
    hook('post-tool', sid, registered, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id=key,
         tool_input={'command': command},
         tool_response={'stdout': out.stdout, 'stderr': out.stderr, 'interrupted': False, 'isImage': False})
    return out
declared = bash_save(sid_bash, 'bash-1', json.dumps({'stage_note': '命令行声明的进展：分页已接通'}))
bash_report = show(sid_bash, 'BASH-1')
check('bash_save_declared_stage_is_progress', declared.returncode == 0 and '本次进展：** 命令行声明的进展：分页已接通' in bash_report)
inherited = bash_save(sid_bash, 'bash-2', json.dumps({'next': '只改下一步'}))
inherited_report = show(sid_bash, 'BASH-2')
check('bash_save_inherited_stage_not_new_progress', inherited.returncode == 0 and
      '本次进展：** 未记录新的进展说明' in inherited_report and '本次进展：** 命令行声明的进展' not in inherited_report)
refused = bash_save(sid_bash, 'bash-3', 'not json')
foreign = bash_save(sid_bash, 'bash-4', json.dumps({'stage_note': '别的任务的进展'}), work_id='work-' + '0' * 32)
other_report = show(sid_bash, 'BASH-3')
check('bash_refused_or_foreign_save_not_progress', refused.returncode != 0 and foreign.returncode != 0 and
      '本次进展：** 未记录新的进展说明' in other_report and '别的任务的进展' not in other_report)
# N6 attribution: successful saves in other tasks must not enter this task's
# progress OR its obligation changes. Refusing an unknown work_id is not this
# control: every foreign receipt below is a real successful publication.
scope_a, scope_b = box / 'scope-a', box / 'scope-b'
for repo in (scope_a, scope_b):
    repo.mkdir()
    for args in (['init', '-q'], ['config', 'user.email', 'x@y'], ['config', 'user.name', 'x']):
        subprocess.run(['git', *args], cwd=repo, check=True, capture_output=True)
    (repo / 'f').write_text(repo.name)
    subprocess.run(['git', 'add', '.'], cwd=repo, check=True, capture_output=True)
    subprocess.run(['git', 'commit', '-qm', 'base'], cwd=repo, check=True, capture_output=True)

def scope_cli(where, args, body=None):
    out = subprocess.run([cli, *([] if '--hook' in args or args[0] == 'hook' else ['--json']), *args], cwd=where, env=registered,
                         input=None if body is None else json.dumps(body), text=True, capture_output=True, timeout=25)
    assert out.returncode == 0, (args, out.stdout, out.stderr)
    return out

def scope_save(where, body, wid=None, whole=False):
    return scope_cli(where, [*(['--work-id', wid] if wid else []), 'memory', 'save', *([] if whole else ['--merge'])], body)

def scope_hook(sub, sid, **payload):
    return scope_cli(scope_a, ['hook', sub], dict(session_id=sid, cwd=str(scope_a), **payload)).stdout.strip()

def scope_start(sid):
    return scope_cli(scope_a, ['start', '--hook'], dict(session_id=sid, cwd=str(scope_a), hook_event_name='SessionStart', source='startup'))

def scope_observe(sid, key, saved, where=scope_a, wid=None, mcp_tool=False, whole=False):
    command = 'cd ' + str(where) + ' && cord-plg --json ' + ('--work-id ' + wid + ' ' if wid else '') + 'memory save' + ('' if whole else ' --merge')
    scope_hook('post-tool', sid, hook_event_name='PostToolUse', tool_name='mcp__cord-memory__memory_save' if mcp_tool else 'Bash', tool_use_id=key,
               tool_input={'workspace': str(where)} if mcp_tool else {'command': command},
               tool_response=saved if mcp_tool else {'stdout': saved.stdout, 'stderr': saved.stderr, 'exit_code': 0})

def scope_report(sid, key):
    raw = scope_hook('message-display', sid, hook_event_name='MessageDisplay', turn_id=key, message_id=key, index=0, final=True, delta='Cord report:\n')
    return json.loads(raw)['hookSpecificOutput']['displayContent']

scope_save(scope_a, {'stage_note': 'LocalSeed', 'unresolved_add': ['LocalObligation']})
scope_save(scope_b, {'stage_note': 'ForeignSeed', 'unresolved_add': ['ForeignClosed']})
scope_start('scope-session')
whole = scope_save(scope_a, {'objective': 'Scoped report', 'stage': 'LocalWholeField', 'next': 'n', 'constraints': [], 'unresolved': ['LocalObligation'], 'evidenceRefs': []}, whole=True)
scope_observe('scope-session', 'whole', whole, whole=True)
check('bash_whole_field_declared_progress', 'LocalWholeField' in scope_report('scope-session', 'whole'))
foreign = scope_save(scope_b, {'stage_note': 'ForeignBashProgress', 'unresolved_add': ['ForeignOpened'],
                             'unresolved_done': [{'index': 0, 'evidence': {'locator': 'f'}}]})
scope_observe('scope-session', 'foreign-bash', foreign, scope_b)
foreign_report = scope_report('scope-session', 'foreign-bash')
check('successful_foreign_workspace_bash_excludes_progress_and_obligations',
      all(x not in foreign_report for x in ['ForeignBashProgress', 'ForeignOpened', 'ForeignClosed']))
# The same consumer must protect MCP observations too, not just the new Bash path.
foreign_mcp = mcp('memory_save', dict(workspace=str(scope_b), stage_note='ForeignMcpProgress',
                                    unresolved_add=['ForeignMcpOpened'],
                                    unresolved_done=[{'index': 0, 'evidence': {'locator': 'f'}}]), registered)
assert not foreign_mcp.get('isError') and foreign_mcp['structuredContent']['result'] == 'pass', foreign_mcp
scope_observe('scope-session', 'foreign-mcp', foreign_mcp, scope_b, mcp_tool=True)
check('successful_foreign_workspace_mcp_excludes_progress_and_obligations',
      all(x not in scope_report('scope-session', 'foreign-mcp') for x in ['ForeignMcpProgress', 'ForeignMcpOpened', 'ForeignOpened']))
other_id = json.loads(scope_cli(scope_a, ['start', '--new-task']).stdout)['work_id']
other = scope_save(scope_a, {'stage_note': 'ForeignExplicitProgress', 'unresolved_add': ['ForeignExplicitOpened']}, other_id)
scope_observe('scope-session', 'foreign-explicit', other, wid=other_id)
check('successful_foreign_explicit_task_is_not_current_progress',
      all(x not in scope_report('scope-session', 'foreign-explicit') for x in ['ForeignExplicitProgress', 'ForeignExplicitOpened']))
local = scope_save(scope_a, {'stage_note': 'LocalAfterForeign', 'unresolved_add': ['LocalOpened'],
                           'unresolved_done': [{'index': 0, 'evidence': {'locator': 'f'}}]})
scope_observe('scope-session', 'local-after', local)
local_report = scope_report('scope-session', 'local-after')
check('local_save_still_counts_progress_and_obligations_after_foreign',
      all(x in local_report for x in ['LocalAfterForeign', 'LocalOpened', 'LocalObligation']))
# A new default generation has the same optional storage id and locality,
# but cannot claim a receipt from the previous task.
scope_cli(scope_a, ['start', '--fresh'])
scope_save(scope_a, {'stage_note': 'NewGenerationSeed'})
scope_start('scope-new-generation')
scope_observe('scope-new-generation', 'old-generation', local)
check('old_default_generation_save_is_not_current_progress',
      all(x not in scope_report('scope-new-generation', 'old-generation') for x in ['LocalAfterForeign', 'LocalOpened', 'LocalObligation']))
new_local = scope_save(scope_a, {'stage_note': 'NewGenerationProgress'})
scope_observe('scope-new-generation', 'new-generation', new_local)
check('new_default_generation_save_positive_control', 'NewGenerationProgress' in scope_report('scope-new-generation', 'new-generation'))
# Block 4 (real host): an agent appended `echo "exit=$?"` after the save, so
# the receipt is not the last stdout line; the notice still names the reason.
sid_echo = 'zh-notice-echo'
invoke(['start', '--hook'], dict(session_id=sid_echo, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
hook('user-prompt', sid_echo, registered, hook_event_name='UserPromptSubmit', prompt='试一次保存。')
echo_out = subprocess.run([cli, '--json', 'memory', 'save', '--merge'], cwd=work, env=registered, input='not json', text=True, capture_output=True)
hook('post-tool', sid_echo, registered, hook_event_name='PostToolUse', tool_name='Bash', tool_use_id='echo-1',
     tool_input={'command': 'printf \'not json\' | cord-plg --json memory save --merge; echo "exit=$?"'},
     tool_response={'stdout': echo_out.stdout + 'exit=%d\n' % echo_out.returncode, 'stderr': '', 'interrupted': False, 'isImage': False})
echo_stop = hook('stop', sid_echo, registered, hook_event_name='Stop', stop_hook_active=False, last_assistant_message='看到被拒了。')
check('refusal_reason_found_before_trailing_output', '被拒绝（fields_json_invalid）' in json.loads(echo_stop or '{}').get('systemMessage', ''))
# Block 4 (real host): a refused MCP save reaches the hook as Claude Code's
# `Error: {...}` string, both as tool_response and as the failure `error`.
for shape in ('tool_response', 'error'):
    sid_mcp_err = 'zh-notice-mcp-' + shape
    invoke(['start', '--hook'], dict(session_id=sid_mcp_err, cwd=str(work), hook_event_name='SessionStart', source='startup'), registered)
    hook('user-prompt', sid_mcp_err, registered, hook_event_name='UserPromptSubmit', prompt='保存一下。')
    bad = mcp('memory_save', dict(workspace=str(work), work_id='work-' + '0' * 32, stage_note='不应保存'), registered)
    wrapped = 'Error: ' + bad['content'][0]['text']
    payload = dict(hook_event_name='PostToolUseFailure', tool_name='mcp__cord-memory__memory_save', tool_use_id='mcp-err-' + shape,
                   tool_input={'stage_note': '不应保存'})
    payload.update({'tool_response': wrapped} if shape == 'tool_response' else {'error': wrapped})
    hook('post-tool', sid_mcp_err, registered, **payload)
    mcp_err_stop = json.loads(hook('stop', sid_mcp_err, registered, hook_event_name='Stop', stop_hook_active=False,
                                   last_assistant_message='没存上。') or '{}').get('systemMessage', '')
    name = {'tool_response': 'mcp_refusal_reason_named_from_tool_response', 'error': 'mcp_refusal_reason_named_from_error'}[shape]
    check(name, '被拒绝（' in mcp_err_stop and '（unknown）' not in mcp_err_stop)
# generation: an ordinary save renders no user report; a requested one does (timing trace as the witness)
def mcp_stderr(name, args, env):
    messages = [dict(jsonrpc='2.0', id=0, method='initialize', params={}),
                dict(jsonrpc='2.0', id=1, method='tools/call', params=dict(name=name, arguments=args))]
    p = subprocess.run([cli, 'mcp'], cwd=work, env=dict(env, CORD_PLG_TIMING='1'), text=True, capture_output=True, timeout=60,
                       input=''.join(json.dumps(m) + '\n' for m in messages))
    traces = [json.loads(l) for l in p.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
    return traces
quiet_trace = mcp_stderr('memory_save', dict(workspace=str(work), stage_note='no report please'), codex)
loud_trace = mcp_stderr('memory_save', dict(workspace=str(work), stage_note='report please', report=True), codex)
def spans(traces):
    out = set()
    for t in traces:
        out.update(s['name'] for s in t.get('spans', []))
        for c in t.get('children') or []:
            if isinstance(c.get('trace'), dict):
                out.update(s['name'] for s in c['trace'].get('spans', []))
    return out
check('report_generation_trace_positive_control', quiet_trace and loud_trace and all(t['complete'] for t in quiet_trace + loud_trace)
      and 'render.user_report' not in spans(quiet_trace) and 'render.user_report' in spans(loud_trace))

# W4: one source query feeds report facts; query errors never become empty
# reports or consume the provision window. The actual official hook is used.
def flat_spans(t):
    yield from t.get('spans', [])
    for child in t.get('children', []):
        if isinstance(child.get('trace'), dict):
            yield from flat_spans(child['trace'])

payload = dict(session_id=sid, cwd=str(work), hook_event_name='MessageDisplay',
               turn_id='query-once', message_id='query-once', final=True, delta='Cord report:')
proc = subprocess.run([cli, 'hook', 'message-display'], cwd=work,
                      env=dict(registered, CORD_PLG_TIMING='1'), input=json.dumps(payload),
                      text=True, capture_output=True, timeout=25)
t = [json.loads(l) for l in proc.stderr.splitlines() if l.startswith('{"schema":"cord-plg-timing/')]
first_query_shown = json.loads(proc.stdout)['hookSpecificOutput']['displayContent']
worker = [c['trace'] for parent in t for c in parent.get('children', []) if isinstance(c.get('trace'), dict)]
names = [sp['name'] for child in worker for sp in flat_spans(child)]
check('report_query_one_scan_and_one_ledger', proc.returncode == 0 and len(worker) == 1 and
      worker[0]['complete'] and names.count('session.sessions_for') == 1 and
      names.count('report.ledger_times') == 1 and 'report.lineage' in names)
hook('user-prompt', sid, registered, hook_event_name='UserPromptSubmit', prompt='Now answer in English.')
repeat = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
                        input=json.dumps(payload), text=True, capture_output=True, timeout=25)
check('report_redisplay_keeps_original_language', repeat.returncode == 0 and
      json.loads(repeat.stdout)['hookSpecificOutput']['displayContent'] == first_query_shown)
provisions = lambda: [e for e in events(sid) if e.get('kind') == 'report_delivered']
before = provisions()
failure_notices = lambda: [e for e in events(sid) if e.get('kind') == 'notice' and e.get('notice_id') == 'report_generation_failed']
# Symlink in an unrelated session is a real source-read refusal, not no facts.
bad_source = prefix / 'sessions' / 'w4-unreadable'
bad_source.symlink_to(box / 'home-plain', target_is_directory=True)
payload.update(message_id='query-error')
proc = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
                      input=json.dumps(payload), text=True, capture_output=True, timeout=25)
failed = json.loads(proc.stdout)['hookSpecificOutput']['displayContent']
check('report_query_error_visible_no_provision', proc.returncode == 0 and
      ('报告暂不可用' in failed or 'report unavailable' in failed) and
      'sha256:' not in failed and provisions() == before)
read_notices = failure_notices()
check('report_failure_notice_names_source_and_message', len(read_notices) == 1 and
      read_notices[0]['message_id'] == 'query-error' and read_notices[0]['reason'] and
      read_notices[0]['channel'] == 'display' and
      not any(k in read_notices[0] for k in ('report_sha256', 'scope', 'retrieve')))
again_error = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
                            input=json.dumps(payload), text=True, capture_output=True, timeout=25)
check('report_failure_redisplay_records_once', again_error.returncode == 0 and failure_notices() == read_notices and provisions() == before)
# Failure of the notice append must not become a second hook failure.
event_path = prefix / 'sessions' / sid / 'events.jsonl'
old_mode = event_path.stat().st_mode
event_path.chmod(0o444)
try:
    no_record = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
        input=json.dumps(dict(payload, message_id='query-record-fail')), text=True, capture_output=True, timeout=25)
finally:
    event_path.chmod(old_mode)
check('report_failure_record_error_stays_visible', no_record.returncode == 0 and not no_record.stderr and
      ('Failure recording is unavailable' in no_record.stdout or '失败记录暂不可用' in no_record.stdout) and
      failure_notices() == read_notices and provisions() == before)
bad_source.unlink()
proc = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
                      input=json.dumps(payload), text=True, capture_output=True, timeout=25)
check('report_query_recovers_same_message', proc.returncode == 0 and '**Cord report' in proc.stdout
      and len(provisions()) == len(before) + 1)
check('report_failure_count_survives_recovery', failure_notices() == read_notices and
      ('1 条消息曾未能生成报告' in proc.stdout or '1 message(s) failed to generate a report' in proc.stdout) and
      provisions()[-1]['scope']['previous']['report_sha256'] == before[-1]['report_sha256'])
check('ordinary_save_has_no_report_failure_notice', not any(e.get('notice_id') == 'report_generation_failed' for e in events(sid_q)))

# A blocked query through the real Git dependency must return a visible timeout
# before the dependency returns. No late worker can publish a report.
import shutil, time, shlex
slow = box / 'slow-bin'; slow.mkdir()
git = shutil.which('git')
slow_started, slow_release, slow_finished = [slow / n for n in ('started', 'release', 'finished')]
(slow / 'git').write_text('#!' + sys.executable + '\n' +
    'import os,sys,time\nfrom pathlib import Path\n' +
    'if "--error-unmatch" in sys.argv:\n' +
    ' Path(' + repr(str(slow_started)) + ').touch()\n' +
    ' deadline=time.monotonic()+35\n' +
    ' while not Path(' + repr(str(slow_release)) + ').exists() and time.monotonic()<deadline: time.sleep(.05)\n' +
    ' Path(' + repr(str(slow_finished)) + ').touch()\n' +
    'os.execv(' + repr(git) + ',[' + repr(git) + ']+sys.argv[1:])\n')
(slow / 'git').chmod(0o755)
before = provisions()
payload.update(message_id='query-timeout')
started = time.monotonic()
proc = subprocess.run([cli, 'hook', 'message-display'], cwd=work,
                      env=dict(registered, PATH=str(slow)+os.pathsep+registered.get('PATH',os.environ['PATH'])),
                      input=json.dumps(payload), text=True, capture_output=True, timeout=25)
elapsed = time.monotonic() - started
check('report_query_timeout_visible_no_provision', proc.returncode == 0 and
      'report_read_timeout' in proc.stdout and 'sha256:' not in proc.stdout and
      provisions() == before and slow_started.exists() and not slow_finished.exists())
timeout_notices = [e for e in failure_notices() if e.get('message_id') == 'query-timeout']
check('report_timeout_notice_no_scope', len(timeout_notices) == 1 and
      timeout_notices[0]['reason'] == 'report_read_timeout' and
      not any(k in timeout_notices[0] for k in ('report_sha256', 'scope', 'retrieve')))
# Let the intentionally slowed dependency finish before deleting its fixture.
slow_release.touch()
for _ in range(100):
    if slow_finished.exists(): break
    time.sleep(.05)
check('report_timeout_no_late_provision', slow_finished.exists() and provisions() == before)
recovered_timeout = subprocess.run([cli, 'hook', 'message-display'], cwd=work, env=registered,
                                  input=json.dumps(payload), text=True, capture_output=True, timeout=25)
check('report_timeout_retry_provides_with_failure_count', recovered_timeout.returncode == 0 and
      '**Cord report' in recovered_timeout.stdout and len(provisions()) == len(before) + 1 and
      ('1 条消息曾未能生成报告' in recovered_timeout.stdout or '1 message(s) failed to generate a report' in recovered_timeout.stdout))

(box / 'counts').write_text(f'{sum(checks)} {sum(not c for c in checks)}\n')
PY
then
  read ok bad <"$BOX/counts"
else
  ok=0; bad=1; echo 'not ok turn_report_display_controls' >&2
fi
printf 'summary pass=%s failed=%s\n' "$ok" "$bad"
[ "$bad" -eq 0 ]
