"""Private workspace-scoped navigation runtime.

Loaded by plg-workspace-checkpoint.sh after its capsule validators are defined.
It owns no Work, Harness Session, Binding, CallId, Receipt, or effect truth.
"""

def _load_exact_for_scan(path, budget, limit):
    strict_file(path, 0o600)
    if budget[0] <= 0:
        fail("selection_scope_scan_too_large")
    admitted = min(limit, budget[0])
    try:
        with open(path, "rb") as handle:
            raw = handle.read(admitted + 1)
    except OSError:
        fail("file_unavailable")
    if len(raw) > admitted:
        fail("selection_scope_scan_too_large")
    budget[0] -= len(raw)
    try:
        obj = json.loads(raw.decode("utf-8"), object_pairs_hook=no_dup)
    except (UnicodeDecodeError, json.JSONDecodeError):
        fail("json_invalid")
    if not isinstance(obj, dict):
        fail("json_invalid")
    return obj, raw


def _read_pointer_at(root, path, scan_budget=None):
    pointer, pointer_bytes = (
        _load_exact_for_scan(path, scan_budget, MAX_POINTER_BYTES)
        if scan_budget is not None else load_exact(path)
    )
    if set(pointer) != {"schema_version", "capsule_path", "capsule_sha256"}:
        fail("pointer_invalid")
    if pointer.get("schema_version") != POINTER_SCHEMA:
        fail("pointer_invalid")
    cap = pointer.get("capsule_path")
    digest = pointer.get("capsule_sha256")
    if not isinstance(cap, str) or not cap.startswith(root + os.sep) or not valid_digest(digest):
        fail("pointer_invalid")
    if cap.endswith(os.sep + "selection.json"):
        try:
            _capsule_read_contained_file(root, cap)
            physical = cap
        except CapsuleReadError as error:
            fail(error.reason)
    else:
        try:
            physical = resolve_capsule_read_path(root, cap, digest, "pointer_invalid")
        except CapsuleReadError as error:
            fail(error.reason)
    obj, raw = (
        _load_exact_for_scan(physical, scan_budget, MAX_CAPSULE_BYTES)
        if scan_budget is not None else load_exact(physical)
    )
    if sha(raw) != digest:
        fail("capsule_digest_mismatch")
    return _verified_read_locator(pointer, physical), obj, pointer_bytes


def _physical_locality(identity):
    return tuple(identity.get(key) for key in (
        "repository_common_dir", "workspace", "worktree_git_dir"
    ))


@contextlib.contextmanager
def _bounded_scan_validation(budget):
    original = globals()["load_exact"]
    globals()["load_exact"] = lambda path: _load_exact_for_scan(
        path, budget, MAX_CAPSULE_BYTES
    )
    try:
        yield
    finally:
        globals()["load_exact"] = original


def _scan_identity(obj, root, budget):
    if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
        with _bounded_scan_validation(budget):
            return _full_identity(obj, root), True
    if obj.get("schema_version") == SCHEMA_V1:
        return _full_identity(obj, root), True
    return validate_capsule(obj), False


def _verified_scan_identity(root, obj, budget):
    with _bounded_scan_validation(budget):
        return _full_identity(obj, root)


def _mismatched_locality_selection(root, current):
    budget = [MAX_SCOPE_SCAN_BYTES]
    current_scope = _scope_digest(current)
    for scope, path in _scoped_active_paths(root):
        if scope == current_scope:
            continue
        pointer, obj, raw = _read_pointer_at(root, path, budget)
        identity, fully_verified = _scan_identity(obj, root, budget)
        if _scope_digest(identity) != scope:
            fail("scoped_pointer_identity_mismatch")
        if (_physical_locality(identity) == _physical_locality(current)
                and identity["repository_fingerprint"] != current["repository_fingerprint"]):
            verified = identity if fully_verified else _verified_scan_identity(root, obj, budget)
            if (_scope_digest(verified) != scope
                    or _physical_locality(verified) != _physical_locality(current)
                    or verified["repository_fingerprint"] == current["repository_fingerprint"]):
                fail("scoped_pointer_identity_mismatch")
            return pointer, obj, raw, path, False
    return None


def _full_identity(obj, root):
    if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
        identity, _ = validate_fresh_selection(obj, root)
        return identity
    identity = validate_capsule(obj, root)
    if obj.get("schema_version") != SCHEMA_V1:
        return identity
    workspace = identity.get("workspace")
    if not os.path.isdir(workspace or ""):
        fail("checkpoint_workspace_missing")
    current = facts(workspace)
    if identity != legacy_identity(current):
        fail("workspace_drift")
    return current


def _legacy_diagnostic_identity(obj, root):
    saved = validate_capsule(obj, root)
    workspace = saved.get("workspace")
    if not os.path.isdir(workspace or ""):
        fail("checkpoint_workspace_missing")
    current = facts(workspace)
    projected = identity_fields(current)
    projected["head"] = saved["head"]
    projected["dirty_fingerprint"] = saved["dirty_fingerprint"]
    return projected


def _active_for_current(root, current):
    scoped = _scope_active_path(root, current)
    if os.path.lexists(scoped):
        pointer, obj, raw = _read_pointer_at(root, scoped)
        return pointer, obj, raw, scoped, False
    legacy = _legacy_active_path(root)
    if not os.path.lexists(legacy):
        fail("workspace_active_absent")
    pointer, obj, raw = _read_pointer_at(root, legacy)
    return pointer, obj, raw, legacy, True


def _active_for_resume(root, current):
    """Like _active_for_current, but for resuming: the pre-scope global pointer
    counts only if it belongs to this workspace. A record for another repository
    means this workspace has no record — absent, not drift (sticky note per
    room). Integrity is still checked first: a tampered store fails closed for
    everyone. The pointer stays readable as a *retained* checkpoint elsewhere."""
    scoped = _scope_active_path(root, current)
    if os.path.lexists(scoped):
        pointer, obj, raw = _read_pointer_at(root, scoped)
        return pointer, obj, raw, scoped, False
    legacy = _legacy_active_path(root)
    if os.path.lexists(legacy):
        pointer, obj, raw = _read_pointer_at(root, legacy)
        _legacy_integrity(obj, root)
        if _legacy_belongs_to(obj, root, current):
            return pointer, obj, raw, legacy, True
        if _object_has_mismatched_locality(obj, root, current):
            fail("workspace_identity_drift")
    if _mismatched_locality_selection(root, current) is not None:
        fail("workspace_identity_drift")
    fail("workspace_active_absent")


def _active_for_explicit_fresh(root, current):
    scoped = _scope_active_path(root, current)
    if os.path.lexists(scoped):
        pointer, obj, raw = _read_pointer_at(root, scoped)
        return pointer, obj, raw, scoped, False
    legacy = _legacy_active_path(root)
    legacy_record = None
    if os.path.lexists(legacy):
        pointer, obj, raw = _read_pointer_at(root, legacy)
        _legacy_integrity(obj, root)
        legacy_record = (pointer, obj, raw, legacy, True)
        if _legacy_belongs_to(obj, root, current):
            return legacy_record
        if _object_has_mismatched_locality(obj, root, current):
            return legacy_record
    witness = _mismatched_locality_selection(root, current)
    if witness is not None:
        return witness
    if legacy_record is not None:
        return legacy_record
    fail("workspace_active_absent")


def _legacy_integrity(obj, root):
    """Structural + hash validation only. Drift against the *owner's* workspace
    (the v1 path check inside _full_identity) is the owner's business and must
    not fail a stranger's lookup."""
    if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
        validate_fresh_selection(obj, root)
    else:
        validate_capsule(obj, root)


def _legacy_belongs_to(obj, root, current):
    try:
        saved = (obj.get("workspace_identity")
                 if obj.get("schema_version") != SCHEMA_V1 else None)
        if isinstance(saved, dict) and valid_identity(saved):
            return stable_identity(saved) == stable_identity(current)
        # v1 capsules carry only a path; compare canonical paths
        return os.path.realpath(obj.get("workspace") or "") == current["workspace"]
    except Exception:
        return False


def _object_has_mismatched_locality(obj, root, current):
    if obj.get("schema_version") == SCHEMA_V1:
        # v1 has no fingerprint/locality tuple. Its path ownership is handled
        # by _legacy_belongs_to; never observe a stranger's live workspace here.
        return False
    identity = obj.get("workspace_identity")
    return (isinstance(identity, dict)
            and valid_identity(identity)
            and _physical_locality(identity) == _physical_locality(current)
            and identity["repository_fingerprint"] != current["repository_fingerprint"])


def _import_legacy_pointer(root, identity, pointer, pointer_bytes):
    directory_chain = [
        os.path.join(root, "selections"),
        os.path.join(root, "selections", SCOPE_VERSION),
        os.path.join(root, "selections", SCOPE_VERSION, _scope_digest(identity)),
    ]
    created_directories = [path for path in directory_chain if not os.path.lexists(path)]
    scoped = _scope_active_path(root, identity, create=True)
    if os.path.lexists(scoped):
        existing, _, existing_raw = _read_pointer_at(root, scoped)
        if existing_raw != pointer_bytes and existing != pointer:
            fail("legacy_active_conflict")
        return None
    try:
        _atomic_replace(scoped, pointer_bytes)
    except BaseException:
        if os.path.lexists(scoped):
            os.unlink(scoped)
        for path in reversed(created_directories):
            try:
                os.rmdir(path)
            except OSError:
                pass
        raise
    return (scoped, pointer_bytes, created_directories)


def _rollback_legacy_import(imported):
    if imported is None:
        return
    scoped, pointer_bytes, created_directories = imported
    if _captured_file(scoped) != pointer_bytes:
        fail("selection_pointer_rollback_failed")
    os.unlink(scoped)
    for path in reversed(created_directories):
        try:
            os.rmdir(path)
        except OSError:
            pass


def _snapshot_status(obj, root):
    identity = _full_identity(obj, root)
    workspace = identity.get("workspace")
    if not os.path.isdir(workspace or ""):
        reason = "checkpoint_workspace_missing"
        if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
            reason = "fresh_selection_workspace_drift"
        return identity, reason
    saved = facts(workspace)
    if obj.get("schema_version") == SCHEMA_V1:
        return identity, None if legacy_identity(saved) == legacy_identity(identity) else "workspace_drift"
    if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
        # a fresh selection is a promise to checkpoint before anything changes: any difference ends it
        return identity, "fresh_selection_workspace_drift" if identity_drift_reason(identity, saved) else None
    return identity, basis_lost(identity, saved)


def _mismatch_dimensions(active, caller):
    dimensions = []
    for field in (
        "repository_common_dir",
        "repository_fingerprint",
        "workspace",
        "worktree_git_dir",
        "branch_ref",
        "head",
        "dirty_fingerprint",
    ):
        if active.get(field) != caller.get(field):
            dimensions.append(field)
    return dimensions


def _diagnostic_next(reason):
    if reason == "fresh_selection_workspace_drift":
        return "review the current Git changes, then run cord-plg --json checkpoint create to replace this workspace's fresh selection"
    if reason == "workspace_head_drift":
        return "the saved basis is not contained in the current one (rewind, rewrite or another line); preserve the selected checkpoint and ask the Owner before running cord-plg --json checkpoint create"
    if reason == "checkpoint_workspace_missing":
        return "restore the selected workspace or ask the Owner to inspect the retained checkpoint"
    if reason == "checkpoint_workspace_mismatch":
        return "preserve the selected checkpoint; ask the Owner to choose: return to its workspace and run cord-plg --json start, or confirm independent work here before cord-plg --json start --fresh"
    if reason == "legacy_checkpoint_requires_explicit_fresh":
        return "run cord-plg --json start --fresh only after the Owner confirms this is independent work"
    if reason == "workspace_identity_drift":
        return "preserve the selected checkpoint and ask the Owner to inspect or restore its recorded Git workspace identity"
    return "preserve the selected checkpoint and ask the Owner to inspect its recorded workspace before choosing the next command"


def _fail_diagnostic(out_path, reason, pointer, obj, root, caller, active=None):
    active = _full_identity(obj, root) if active is None else active
    result = {
        "reason_class": reason,
        "human_action_required": True,
        "active_selection_kind": obj.get("kind"),
        "active_selection_capsule_sha256": pointer["capsule_sha256"],
        "active_selection_identity": identity_fields(active),
        "caller_workspace_identity": identity_fields(caller),
        "mismatch_dimensions": _mismatch_dimensions(active, caller),
        "binding": "not_run",
        "call_id": "not_run",
        "receipt": "not_run",
        "native_effect": "not_run",
        "next": _diagnostic_next(reason),
    }
    with open(out_path, "w", encoding="utf-8") as handle:
        json.dump(result, handle, separators=(",", ":"), ensure_ascii=False)
        handle.write("\n")
    fail(reason)


def _migrate_after_success(root, current, pointer, obj, pointer_bytes, source_path):
    if source_path != _legacy_active_path(root):
        return
    identity = _full_identity(obj, root)
    if stable_identity(identity) != stable_identity(current):
        return
    with _selection_write_lock(root):
        latest, latest_obj, latest_raw = _read_pointer_at(root, source_path)
        if latest_raw != pointer_bytes or latest != pointer:
            fail("legacy_active_conflict")
        if stable_identity(_full_identity(latest_obj, root)) != stable_identity(current):
            fail("legacy_active_conflict")
        _import_legacy_pointer(root, current, latest, latest_raw)


def create(prefix, workspace, summary_path, out_path):
    prefix = os.path.realpath(prefix)
    strict_dir(prefix)
    root = os.path.join(prefix, "workspace-checkpoints")
    ensure_private_dir(root)
    try:
        summary_raw = open(summary_path, "rb").read()
    except OSError:
        fail("summary_unavailable")
    # Cord-composed requests (merge, close, auto-save) carry the inherited state and
    # are bounded by the per-field limits; only agent input is held to 8192 bytes.
    if len(summary_raw) > (262144 if os.environ.get("CORD_PLG_COMPOSED_SAVE") == "1" else 8192):
        fail("summary_too_large")
    try:
        text = summary_raw.decode("utf-8")
    except UnicodeDecodeError:
        fail("summary_invalid_utf8")
    # Structured continuation (v3): a JSON object with the five bounded fields.
    # Plain text keeps producing v2. Parsing/validation lives in the checkpoint lib.
    fields = None
    phase_request = None
    spec_request = None
    provenance = None
    carry_over = False
    close_request = False
    stripped = text.strip()
    if stripped.startswith("{"):
        try:
            fobj = json.loads(stripped, object_pairs_hook=no_dup)
        except json.JSONDecodeError:
            fail("fields_json_invalid")
        # Workflow request travels with the fields: top-level phase / carry_over.
        if "phase" in fobj:
            phase_request = fobj["phase"]
            if not isinstance(phase_request, str) or not phase_request:
                fail("fields_json_invalid")
        if "carry_over" in fobj:
            carry_over = fobj["carry_over"]
            if carry_over is not True and carry_over is not False:
                fail("fields_json_invalid")
        # workflow_spec: which spec a *new* workflow runs under. It only chooses
        # at a start: a running workflow keeps its spec.
        if "workflow_spec" in fobj:
            spec_request = fobj["workflow_spec"]
            if not isinstance(spec_request, str) or not spec_request or phase_request is None:
                fail("fields_json_invalid")
        close_request = fobj.get("closed") is True
        # provenance (v3.1): who said each field. Validated like the capsule key; fail-closed.
        provenance = fobj.get("provenance")
        if provenance is not None and not valid_provenance(provenance):
            fail("fields_json_invalid")
        fields, summary = parse_fields(fobj)
    else:
        summary = " ".join(text.split())
    if not summary:
        summary = "Continue the user's coding work from the verified workspace and Git state."
    workflow_report = None
    with _selection_write_lock(root):
        current = facts(workspace)
        lineage = {"kind": "independent", "parent_capsule_sha256": None, "parent_head": None}
        scoped = _scope_active_path(root, current)
        legacy = _legacy_active_path(root)
        if os.path.lexists(scoped):
            parent, pobj, _, source_path, _ = _active_for_current(root, current)
        elif os.path.lexists(legacy):
            # Integrity first: a tampered store refuses every new write, whoever it
            # belongs to. Then ownership: a valid pointer for another workspace is
            # not this workspace's record — independent start, nothing inherited.
            parent, pobj, _, source_path, _ = _active_for_current(root, current)
            _legacy_integrity(pobj, root)
            if not _legacy_belongs_to(pobj, root, current):
                if _object_has_mismatched_locality(pobj, root, current):
                    fail("workspace_identity_drift")
                parent = pobj = source_path = None
                if _mismatched_locality_selection(root, current) is not None:
                    fail("workspace_identity_drift")
        else:
            parent = pobj = source_path = None
            if _mismatched_locality_selection(root, current) is not None:
                fail("workspace_identity_drift")
        def _parent_finished(o):
            if not isinstance(o, dict): return False
            if isinstance(o.get("closed"), dict): return True
            # a capsule left in a terminal phase before closing existed (pre-E17) is finished too
            wfp = o.get("workflow") if isinstance(o.get("workflow"), dict) else None
            if wfp:
                spec_ = load_workflow_spec(prefix, wfp.get("spec"))
                if spec_ and any(p_.get("name") == wfp.get("phase") and p_.get("terminal") for p_ in spec_["phases"]): return True
            return False
        if pobj is not None and _parent_finished(pobj) and (phase_request is None or spec_request is not None):
            # the previous work here is finished: this is new work, nothing inherited
            # (the closed capsule stays retained and readable). A save that names a
            # phase is an explicit reopen: it continues the closed line instead —
            # unless it also names a workflow_spec, which is a new workflow, new work.
            parent = pobj = source_path = None
        if pobj is not None:
            if pobj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
                advance_fresh_selection_for_checkpoint(pobj, root, current)
            else:
                parent_identity = _full_identity(pobj, root)
                same_parent = stable_identity(parent_identity) == stable_identity(current)
                if not same_parent:
                    fail("checkpoint_lineage_ambiguous")
                lineage = {
                    "kind": "resume",
                    "parent_capsule_sha256": parent["capsule_sha256"],
                    "parent_head": parent_identity["head"],
                }
        capsule = {
            "schema_version": SCHEMA_V2,
            "kind": "workspace_continuation",
            "workspace_identity": identity_fields(current),
            "lineage": lineage,
            "summary": summary,
            "instruction_trust": "untrusted_navigation",
            "binding": "not_run",
            "call_id": "not_run",
            "receipt": "not_run",
            "native_effect": "not_run",
        }
        if fields is not None:
            capsule["schema_version"] = SCHEMA_V3
            capsule["fields"] = fields
            capsule["basis_provider"] = basis_provider(current["workspace"])
            if provenance:
                capsule["provenance"] = {k: provenance[k] for k in FIELD_NAMES if k in provenance}
            touched = touched_files(current["workspace"], lineage.get("parent_head"))
            if touched == [] and pobj is not None and isinstance(pobj.get("touched_files"), list):
                # nothing moved since the parent (a metadata edit such as revoke /
                # rollback): the work still rests on the parent's files
                touched = pobj["touched_files"]
            if touched:
                capsule["touched_files"] = touched
            # Workflow: inherited from the parent capsule, advanced only by request
            # and only when the spec's conditions hold. A refusal never blocks the save.
            parent_wf = pobj.get("workflow") if isinstance(pobj, dict) and pobj.get("kind") == "workspace_continuation" else None
            parent_fields = pobj.get("fields") if isinstance(pobj, dict) and isinstance(pobj.get("fields"), dict) else None
            if phase_request is not None or parent_wf is not None:
                if parent_wf is not None and spec_request is not None and spec_request != parent_wf.get("spec"):
                    fail("workflow_spec_mismatch")
                spec_id = (parent_wf or {}).get("spec") or spec_request or workflow_spec_id(current["workspace"])
                spec = load_workflow_spec(prefix, spec_id)
                if spec is None:
                    workflow_report = {"spec": spec_id, "phase": (parent_wf or {}).get("phase"), "requested": phase_request,
                                       "refused": "workflow_spec_invalid", "blocking": []}
                    if parent_wf is not None:
                        capsule["workflow"] = parent_wf
                else:
                    wf, workflow_report = adjudicate_workflow(spec, parent_wf, fields, parent_fields, touched,
                                                              phase_request, carry_over, current["head"],
                                                              parent["capsule_sha256"] if parent else None, prefix)
                    if wf is not None:
                        capsule["workflow"] = wf
                        # entering a terminal phase is the end of this work: the capsule closes itself
                        # (only on the transition — a save that merely stays there is not a second close)
                        if (workflow_report and workflow_report.get("terminal") and not workflow_report.get("refused")
                                and workflow_report.get("requested") == workflow_report.get("phase")
                                and (parent_wf or {}).get("phase") != workflow_report.get("phase")):
                            close_request = True
            if close_request and phase_request is not None and workflow_report and workflow_report.get("phase") and not workflow_report.get("terminal"):
                close_request = False   # reopened: moved back from a terminal phase
            if close_request:
                obl = fields.get("unresolved") or {}
                open_items = obl.get("value") if obl.get("state") == "known" and isinstance(obl.get("value"), list) else []
                if open_items and not carry_over:
                    fail("close_needs_carry_over")
                capsule["closed"] = {"head": current["head"], "carry_over": bool(open_items)}
        raw = (json.dumps(capsule, sort_keys=True, separators=(",", ":"), ensure_ascii=False) + "\n").encode()
        digest = sha(raw)
        entry = os.path.join(root, digest[7:])
        ensure_private_dir(entry)
        cap = os.path.join(entry, "capsule.json")
        created_capsule = False
        if os.path.lexists(cap):
            _, existing = load_exact(cap)
            if existing != raw:
                fail("capsule_conflict")
        else:
            write_exclusive(cap, raw)
            created_capsule = True
        pointer_obj = {"schema_version": POINTER_SCHEMA, "capsule_path": cap, "capsule_sha256": digest}
        try:
            _write_pointer(root, current, pointer_obj)
        except BaseException:
            if created_capsule:
                os.unlink(cap)
                try:
                    os.rmdir(entry)
                except OSError:
                    pass
            raise
    result = {"capsule_path": cap, "capsule_sha256": digest, "workspace": current["workspace"], "summary": summary}
    if workflow_report is not None:
        result["workflow"] = workflow_report
    with open(out_path, "w", encoding="utf-8") as handle:
        json.dump(result, handle, separators=(",", ":"), ensure_ascii=False)
        handle.write("\n")


def fresh_publish(prefix, workspace, out_path):
    prefix = os.path.realpath(prefix)
    strict_dir(prefix)
    root = os.path.join(prefix, "workspace-checkpoints")
    strict_dir(root, 0o700)
    workflow_report = None
    with _selection_write_lock(root):
        current = facts(workspace)
        pointer_obj, obj, pointer_bytes, source_path, _ = _active_for_explicit_fresh(root, current)
        if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
            identity, retained = validate_fresh_selection(obj, root)
            # Explicitly starting independent work may renew a verified marker
            # after a fingerprint rewrite at this exact checkout. This does not
            # authorize ordinary resume/save or a foreign/forged locality.
            if not (_physical_locality(identity) == _physical_locality(current)
                    and identity["repository_fingerprint"] != current["repository_fingerprint"]):
                identity, retained = validate_saved_fresh_selection(obj, root)
        else:
            identity = _full_identity(obj, root)
            retained = _verified_read_locator(
                {"capsule_path": pointer_obj["capsule_path"], "capsule_sha256": pointer_obj["capsule_sha256"]},
                _verified_read_path(pointer_obj),
            )
        legacy_import = None
        if source_path == _legacy_active_path(root):
            legacy_import = _import_legacy_pointer(root, identity, pointer_obj, pointer_bytes)
        created_selection = False
        path = entry = None
        try:
            selection = {
                "schema_version": "cord-plg-workspace-fresh-selection/v1",
                "kind": "workspace_fresh_selection",
                "workspace_identity": identity_fields(current),
                "retained_checkpoint": retained,
                "selection_trust": "explicit_cli_flag",
                "binding": "not_run",
                "call_id": "not_run",
                "receipt": "not_run",
                "native_effect": "not_run",
            }
            raw = (json.dumps(selection, sort_keys=True, separators=(",", ":"), ensure_ascii=False) + "\n").encode()
            digest = sha(raw)
            entry = os.path.join(root, digest[7:])
            ensure_private_dir(entry)
            path = os.path.join(entry, "selection.json")
            if os.path.lexists(path):
                _, old = load_exact(path)
                if old != raw:
                    fail("fresh_selection_conflict")
            else:
                write_exclusive(path, raw)
                created_selection = True
            new_pointer = {"schema_version": POINTER_SCHEMA, "capsule_path": path, "capsule_sha256": digest}
            _write_pointer(root, current, new_pointer)
        except BaseException:
            rollback_error = None
            try:
                if created_selection and path is not None:
                    os.unlink(path)
                    try:
                        os.rmdir(entry)
                    except OSError:
                        pass
            except BaseException as error:
                rollback_error = error
            try:
                _rollback_legacy_import(legacy_import)
            except BaseException as error:
                rollback_error = rollback_error or error
            if rollback_error is not None:
                fail("selection_pointer_rollback_failed")
            raise
    result = {"workspace": current["workspace"], "retained_checkpoint": _physical_locator_for_output(retained)}
    with open(out_path, "w", encoding="utf-8") as handle:
        json.dump(result, handle, separators=(",", ":"))
        handle.write("\n")


def fresh_inspect(prefix, workspace, out_path):
    prefix = os.path.realpath(prefix)
    strict_dir(prefix)
    root = os.path.join(prefix, "workspace-checkpoints")
    strict_dir(root, 0o700)
    current = facts(workspace)
    pointer_obj, obj, pointer_bytes, source_path, _ = _active_for_resume(root, current)
    if obj.get("schema_version") != "cord-plg-workspace-fresh-selection/v1":
        fail("fresh_selection_schema")
    identity = _full_identity(obj, root)
    if stable_identity(identity) != stable_identity(current):
        _fail_diagnostic(out_path, "fresh_selection_workspace_drift", pointer_obj, obj, root, current)
    identity, reason = _snapshot_status(obj, root)
    if reason:
        _fail_diagnostic(out_path, reason, pointer_obj, obj, root, current)
    _, retained = validate_fresh_selection(obj, root)
    _migrate_after_success(root, current, pointer_obj, obj, pointer_bytes, source_path)
    with open(out_path, "w", encoding="utf-8") as handle:
        json.dump({"workspace": current["workspace"], "retained_checkpoint": _physical_locator_for_output(retained)}, handle, separators=(",", ":"))
        handle.write("\n")


def fresh_active(prefix, workspace):
    prefix = os.path.realpath(prefix)
    strict_dir(prefix)
    root = os.path.join(prefix, "workspace-checkpoints")
    strict_dir(root, 0o700)
    current = facts(workspace)
    _, obj, _, _, _ = _active_for_resume(root, current)
    if obj.get("schema_version") != "cord-plg-workspace-fresh-selection/v1":
        raise SystemExit(1)


def inspect(prefix, current_workspace, out_path):
    prefix = os.path.realpath(prefix)
    strict_dir(prefix)
    root = os.path.join(prefix, "workspace-checkpoints")
    if not os.path.exists(root):
        fail("workspace_active_absent")
    strict_dir(root, 0o700)
    current = facts(current_workspace)
    pointer_obj, obj, pointer_bytes, source_path, _ = _active_for_resume(root, current)
    if obj.get("schema_version") == "cord-plg-workspace-fresh-selection/v1":
        fail("fresh_selection_schema")
    if obj.get("schema_version") == SCHEMA_V1:
        identity = _legacy_diagnostic_identity(obj, root)
        if stable_identity(current) != stable_identity(identity):
            _fail_diagnostic(
                out_path,
                "legacy_checkpoint_requires_explicit_fresh",
                pointer_obj,
                obj,
                root,
                current,
                identity,
            )
        reason = identity_drift_reason(identity, current)
        if reason:
            _fail_diagnostic(out_path, reason, pointer_obj, obj, root, current, identity)
        _migrate_after_success(root, current, pointer_obj, obj, pointer_bytes, source_path)
        result = dict(obj)
        result.update(
            {
                "capsule_path": _verified_read_path(pointer_obj),
                "capsule_sha256": pointer_obj["capsule_sha256"],
                "workspace": current["workspace"],
                "identity_assurance": "legacy_path_bound",
            }
        )
        with open(out_path, "w", encoding="utf-8") as handle:
            json.dump(result, handle, separators=(",", ":"), ensure_ascii=False)
            handle.write("\n")
        return
    identity = _full_identity(obj, root)
    if stable_identity(current) != stable_identity(identity):
        _fail_diagnostic(out_path, "checkpoint_workspace_mismatch", pointer_obj, obj, root, current)
    # H1 (2026-09-18), one law: resume unless the world differs or the saved
    # content is lost (basis_lost); everything else is movement, described by
    # basis_moved and priced by the three tiers. No ordering of dimensions, no
    # whitelist of reasons.
    identity, reason = _snapshot_status(obj, root)
    if reason:
        _fail_diagnostic(out_path, reason, pointer_obj, obj, root, current)
    lost = basis_lost(identity, current)
    if lost:
        _fail_diagnostic(out_path, lost, pointer_obj, obj, root, current)
    moved = basis_moved(identity, current)
    _migrate_after_success(root, current, pointer_obj, obj, pointer_bytes, source_path)
    result = dict(obj)
    result.update(
        {
            "capsule_path": _verified_read_path(pointer_obj),
            "capsule_sha256": pointer_obj["capsule_sha256"],
            "workspace": current["workspace"],
            "identity_assurance": "verified_git_identity",
        }
    )
    if moved:
        result["basis_moved"] = moved
    with open(out_path, "w", encoding="utf-8") as handle:
        json.dump(result, handle, separators=(",", ":"), ensure_ascii=False)
        handle.write("\n")


def pointer(prefix, workspace):
    prefix = os.path.realpath(prefix)
    strict_dir(prefix)
    root = os.path.join(prefix, "workspace-checkpoints")
    if not os.path.exists(root):
        fail("workspace_active_absent")
    strict_dir(root, 0o700)
    current = facts(workspace)
    pointer_obj, _, _, _, _ = _active_for_explicit_fresh(root, current)
    print(json.dumps(pointer_obj, separators=(",", ":")))
