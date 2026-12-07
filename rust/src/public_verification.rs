//! A transport to an installed, isolated verifier, not another verifier/store.
//! The host mounts the fixed configuration and responses read-only. Requests
//! are untrusted input. Only the observer's existing native event can prove an
//! execution; forwarding a response neither records nor charges it a second time.
use crate::{git_basis, verification_events, verification_process, work_selection::Selection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ROOT: &str = "/cord-public";
const LIMIT: u64 = 1 << 20;
const CONFIG: &str = "cord-public-verification-route/v1";
const REQUEST: &str = "cord-public-verification-request/v1";
const RESPONSE: &str = "cord-public-verification-response/v1";

pub fn valid_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id.ends_with(".cancel")
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn hash(value: &Value) -> String {
    // serde_json's default map sorts keys; UTF-8 and compact separators are
    // the cross-runtime wire contract, including for nested native basis.
    format!("sha256:{:x}", Sha256::digest(value.to_string().as_bytes()))
}

fn hex(value: &Value, prefix: &str) -> bool {
    value
        .as_str()
        .and_then(|v| v.strip_prefix(prefix))
        .is_some_and(|v| {
            v.len() == 64
                && v.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        })
}

fn exact(value: &Value, fields: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|v| v.len() == fields.len() && fields.iter().all(|k| v.contains_key(*k)))
}

fn regular(path: &Path) -> Result<File, String> {
    // Check the entire path, not just the leaf: neither a source nor a response
    // can be redirected to a writable location using an ancestor symlink.
    for part in path.ancestors() {
        if fs::symlink_metadata(part)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("public verification path contains a symlink".into());
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err("public verification document is not a bounded regular file".into());
    }
    Ok(file)
}

fn read_file(file: File) -> Result<Value, String> {
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > LIMIT as usize {
        return Err("public verification document exceeds size limit".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("public verification JSON: {e}"))
}

fn read(path: &Path) -> Result<Value, String> {
    read_file(regular(path)?)
}

fn trusted_read(path: &Path) -> Result<Value, String> {
    let file = regular(path)?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    let rc = unsafe { libc::fstatvfs(file.as_raw_fd(), stat.as_mut_ptr()) };
    if rc != 0 || unsafe { stat.assume_init() }.f_flag & libc::ST_RDONLY as libc::c_ulong == 0 {
        return Err("public verification document must be on a read-only mount".into());
    }
    read_file(file)
}

/// Qualification controller only: no MCP argument can disable collection.
pub fn collect_intervals(
    work: Selection<'_>,
    command: &str,
    basis: Option<&Value>,
    request: Option<&str>,
) -> Result<bool, String> {
    let path = Path::new("/cord-qualification.json");
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(true);
    }
    let v = trusted_read(path)?;
    if !exact(
        &v,
        &[
            "schema",
            "work_id",
            "command",
            "basis",
            "request_id",
            "collect_intervals",
        ],
    ) || v["schema"] != "cord-interval-qualification/v1"
        || v["collect_intervals"] != false
        || v["work_id"].as_str() != work.id()
        || v["command"] != command
        || v.get("basis") != basis
        || v["request_id"].as_str() != request
    {
        return Err("qualification binding differs; no command ran".into());
    }
    Ok(false)
}

fn readonly(path: &Path) -> Result<(), String> {
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| "invalid mount path")?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // Mode bits are not a trust boundary for a root process. Require the
    // kernel's read-only mount flag, which an unprivileged container cannot undo.
    let rc = unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) };
    if rc != 0 || unsafe { stat.assume_init() }.f_flag & libc::ST_RDONLY as libc::c_ulong == 0 {
        return Err(
            "public verification configuration and responses must be mounted read-only".into(),
        );
    }
    Ok(())
}

pub struct Route {
    doc: Value,
    root: PathBuf,
}

impl Route {
    pub fn load() -> Result<Option<Self>, String> {
        let root = PathBuf::from(ROOT);
        // An absent route keeps the ordinary local API. A partial/broken mount
        // is an error, never permission to fall back to a missing local checker.
        match fs::symlink_metadata(&root) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err("public verification root is not a regular directory".into())
            }
            Ok(_) => {}
        }
        let path = root.join("config.json");
        readonly(&root)?;
        let doc = trusted_read(&path)?;
        let responses = root.join("responses");
        if fs::symlink_metadata(&responses)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
            || !responses.is_dir()
        {
            return Err("public verification responses must be a regular directory".into());
        }
        readonly(&responses)?;
        Self::validate(&doc)?;
        Ok(Some(Self { doc, root }))
    }

    fn validate(doc: &Value) -> Result<(), String> {
        let mut fields = vec![
            "schema",
            "route_id",
            "workspace",
            "work_id",
            "id",
            "command",
            "contract_sha256",
            "timeout_s_max",
        ];
        if doc.get("managed_ids").is_some() {
            fields.push("managed_ids");
        }
        if !exact(doc, &fields)
            || doc["schema"] != CONFIG
            || !hex(&doc["route_id"], "")
            || !hex(&doc["contract_sha256"], "sha256:")
            || !doc["workspace"]
                .as_str()
                .is_some_and(|s| Path::new(s).is_absolute())
            || !doc["work_id"]
                .as_str()
                .is_some_and(|s| matches!(Selection::parse(Some(s)), Ok(Selection::Work(_))))
            || !doc["id"].as_str().is_some_and(|s| !s.is_empty())
            || !doc["command"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            || !doc["timeout_s_max"]
                .as_u64()
                .is_some_and(|v| (1..=3600).contains(&v))
            || doc.get("managed_ids").is_some_and(|value| {
                let Some(ids) = value.as_array() else {
                    return true;
                };
                let unique: BTreeSet<_> = ids.iter().filter_map(Value::as_str).collect();
                ids.is_empty()
                    || ids.len() > 64
                    || unique.len() != ids.len()
                    || unique.iter().any(|id| id.is_empty() || id.len() > 128)
                    || !doc["id"].as_str().is_some_and(|id| unique.contains(id))
            })
        {
            return Err("public verification route configuration is invalid".into());
        }
        Ok(())
    }

    /// The immutable environment declares which checks it owns. An owned
    /// check outside the current opportunity must never fall back to a local
    /// shell (or a local cached pass); unrelated local checks remain available.
    /// Older routes own only their one configured id.
    pub fn applies(&self, id: Option<&str>) -> Result<bool, String> {
        if self.doc["id"].as_str() == id {
            return Ok(true);
        }
        let managed = self.doc["managed_ids"].as_array().is_some_and(|ids| {
            id.is_some_and(|id| ids.iter().any(|value| value.as_str() == Some(id)))
        });
        if managed {
            return Err(
                "managed verification is not available in this opportunity; local fallback refused"
                    .into(),
            );
        }
        Ok(false)
    }

    /// Navigation only, from the validated read-only route. Do not propose a
    /// different task or world to make a refused request appear recoverable.
    pub fn available_call(&self, workspace: &Path, work: Selection<'_>) -> Option<Value> {
        let ws = fs::canonicalize(workspace).ok()?;
        if ws.to_str() != self.doc["workspace"].as_str()
            || work.id() != self.doc["work_id"].as_str()
        {
            return None;
        }
        Some(json!({"name":"verify", "arguments":{
            "workspace":self.doc["workspace"], "work_id":self.doc["work_id"],
            "id":self.doc["id"]}}))
    }

    fn request(
        &self,
        workspace: &Path,
        work: Selection<'_>,
        id: Option<&str>,
        command: &str,
        basis: Option<&Value>,
        conditions: Option<&Value>,
        request_id: Option<&str>,
        fresh: bool,
        timeout: u64,
    ) -> Result<Value, String> {
        let ws = fs::canonicalize(workspace).map_err(|e| e.to_string())?;
        let basis = basis
            .filter(|v| v.is_object())
            .ok_or("public verification current native basis is unavailable")?;
        if ws.to_str() != self.doc["workspace"].as_str()
            || work.id() != self.doc["work_id"].as_str()
            || id != self.doc["id"].as_str()
            || Some(command) != self.doc["command"].as_str()
        {
            return Err("public verification route identity or declared command differs".into());
        }
        let mut request = json!({"schema": REQUEST, "route_id": self.doc["route_id"],
            "workspace":self.doc["workspace"], "work_id":self.doc["work_id"], "id":self.doc["id"],
            "command":command, "contract_sha256":self.doc["contract_sha256"], "basis":basis,
            "timeout_s":timeout.min(self.doc["timeout_s_max"].as_u64().unwrap()), "fresh":fresh});
        if let Some(conditions) = conditions {
            request["conditions_sha256"] = conditions["conditions_sha256"].clone();
        }
        let generated = format!("request-{}", &hash(&request)[7..]);
        let request_id = request_id.unwrap_or(&generated);
        if !valid_request_id(request_id) {
            return Err("public verification request identity is invalid".into());
        }
        request["request_id"] = json!(request_id);
        request["request_sha256"] = json!(hash(&request));
        Ok(request)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute(
        &self,
        prefix: &Path,
        workspace: &Path,
        work: Selection<'_>,
        id: Option<&str>,
        command: &str,
        basis: Option<&Value>,
        conditions: Option<&Value>,
        request_id: Option<&str>,
        fresh: bool,
        admitted: Instant,
        timeout: u64,
        operation: &str,
    ) -> Result<Value, String> {
        let request = self.request(
            workspace, work, id, command, basis, conditions, request_id, fresh, timeout,
        )?;
        let id = request["request_id"].as_str().unwrap();
        let deadline = admitted + Duration::from_secs(request["timeout_s"].as_u64().unwrap());
        let requests = self.root.join("requests");
        if fs::symlink_metadata(&requests)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
            || !requests.is_dir()
        {
            return Err("public verification requests must be a regular directory".into());
        }
        let path = requests.join(format!("{id}.json"));
        if matches!(operation, "query" | "cancel") {
            if read(&path)? != request {
                return Err("query request binding differs; no command ran".into());
            }
        } else {
            publish(&path, &request)?;
        }
        let cancellation = requests.join(format!("{id}.cancel.json"));
        let response = self.root.join("responses").join(format!("{id}.json"));
        let pending = |status: &str| {
            json!({"command":"managed_verification","result":status,
            "work_id":work.id(),"request_id":id,"request_sha256":request["request_sha256"],
            "execution_complete":false,"cost":null,"scope":"transport only; query same request, never replay"})
        };
        if !response.try_exists().map_err(|e| e.to_string())? {
            if operation == "cancel" {
                publish(
                    &cancellation,
                    &json!({"request_sha256":request["request_sha256"],"reason":"cancelled"}),
                )?;
            }
            if operation != "wait" {
                return Ok(pending(if operation == "cancel" {
                    "cancel_requested"
                } else {
                    "pending"
                }));
            }
        }
        loop {
            let cancelled = verification_process::signal() != 0;
            if cancelled || Instant::now() >= deadline {
                let reason = if cancelled { "cancelled" } else { "timed_out" };
                let _ = publish(
                    &requests.join(format!("{id}.cancel.json")),
                    &json!({
                    "request_sha256": request["request_sha256"], "reason":reason}),
                );
                return Err(format!("public verification {reason}; request_id={id}; result inconclusive; retry the same parameters to query this request"));
            }
            match fs::symlink_metadata(&response) {
                Ok(_) => {
                    let result = trusted_read(&response)?;
                    let mut receipt = validate_response(prefix, workspace, &request, &result)?;
                    if git_basis::identity(workspace).ok().as_ref() != request.get("basis") {
                        return Err("public verification response is for an earlier basis; current completion is not established".into());
                    }
                    if let Some(conditions) = conditions {
                        if !crate::work_context::verification_window(
                            prefix, workspace, work, conditions,
                        )? {
                            return Err(
                                "public verification task conditions changed during execution"
                                    .into(),
                            );
                        }
                    }
                    // Transport metadata is not another execution, event, cost or verdict.
                    receipt["public_verification"] = json!({"route_id":request["route_id"],
                        "request_id":request["request_id"], "request_sha256":request["request_sha256"]});
                    return Ok(receipt);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn publish(path: &Path, doc: &Value) -> Result<(), String> {
    if path.exists() {
        return if read(path)? == *doc {
            Ok(())
        } else {
            Err("public verification request_id parameters differ".into())
        };
    }
    let mut nonce = [0_u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut nonce))
        .map_err(|e| e.to_string())?;
    let tmp = path.with_extension(format!(
        "{}.tmp",
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let result = (|| -> Result<(), String> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(doc.to_string().as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| e.to_string())?;
        match fs::hard_link(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if read(path)? == *doc {
                    Ok(())
                } else {
                    Err("public verification request_id parameters differ".into())
                }
            }
            Err(e) => Err(e.to_string()),
        }
    })();
    let _ = fs::remove_file(tmp);
    result
}

fn validate_response(
    prefix: &Path,
    workspace: &Path,
    request: &Value,
    response: &Value,
) -> Result<Value, String> {
    let terminal = if response.get("receipt").is_some() {
        "receipt"
    } else {
        "error"
    };
    if !exact(
        response,
        &[
            "schema",
            "route_id",
            "request_id",
            "request_sha256",
            terminal,
        ],
    ) || response["schema"] != RESPONSE
        || ["route_id", "request_id", "request_sha256"]
            .iter()
            .any(|k| response[*k] != request[*k])
    {
        return Err("public verification response binding differs".into());
    }
    if terminal == "error" {
        return Err(format!(
            "public verification unavailable for request {}: {}",
            request["request_id"],
            response["error"].as_str().unwrap_or("invalid response")
        ));
    }
    let receipt = &response["receipt"];
    let event = verification_events::resolve(
        prefix,
        workspace.to_str().ok_or("workspace is not UTF-8")?,
        receipt,
    )?;
    if receipt["kind"] != crate::verify_record::KIND
        || receipt["tier"] != "declared"
        || receipt["id"] != request["id"]
        || receipt["command"] != request["command"]
        || receipt["verification_request_id"] != request["request_id"]
        || receipt["basis"] != request["basis"]
        || (request.get("conditions_sha256").is_some()
            && (receipt["conditions_sha256"] != request["conditions_sha256"]
                || receipt["conditions_window"] != "pass"))
        || event["work_id"] != request["work_id"]
        || receipt["output_tail"] != event["output_tail"]
        || receipt["reused"] == true
        || receipt["timed_out"] != false
        || receipt["cancelled"] != false
    {
        return Err(
            "public verification receipt differs from this request or has no usable execution"
                .into(),
        );
    }
    Ok(receipt.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route() -> Route {
        Route {
            root: PathBuf::from(ROOT),
            doc: json!({"schema":CONFIG,"route_id":"a".repeat(64),
            "workspace":std::env::temp_dir().canonicalize().unwrap(), "work_id":format!("work-{}", "a".repeat(32)),
            "id":"overall","command":"run checks","contract_sha256":format!("sha256:{}", "b".repeat(64)),"timeout_s_max":90}),
        }
    }

    #[test]
    fn identity_and_fixed_route_are_strict() {
        for id in ["", ".", "..", "a/b", "x\\y", "é", "first.cancel"] {
            assert!(!valid_request_id(id));
        }
        assert!(valid_request_id("repair-2.1"));
        let mut route = route();
        assert!(Route::validate(&route.doc).is_ok());
        route.doc["unexpected"] = json!("not accepted");
        assert!(Route::validate(&route.doc).is_err());
        assert!(
            readonly(&std::env::temp_dir()).is_err(),
            "chmod is not an immutable mount"
        );
    }

    #[test]
    fn managed_checks_never_fall_back_outside_their_opportunity() {
        let mut route = route();
        assert!(route.applies(Some("overall")).unwrap());
        assert!(!route.applies(Some("unit")).unwrap());
        route.doc["managed_ids"] = json!(["overall", "review"]);
        assert!(Route::validate(&route.doc).is_ok());
        assert!(route.applies(Some("review")).is_err());
        assert!(!route.applies(Some("unit")).unwrap());
        assert!(!route.applies(None).unwrap());
        route.doc["id"] = json!("review");
        assert!(route.applies(Some("review")).unwrap());
        assert!(route.applies(Some("overall")).is_err());
    }

    #[test]
    fn invalid_managed_scope_is_not_permission_to_run_locally() {
        let mut route = route();
        for invalid in [
            Value::Null,
            json!("overall"),
            json!([]),
            json!(["review"]),
            json!(["overall", "overall"]),
            json!(["overall", 3]),
            json!(["overall", ""]),
            json!(["overall", "x".repeat(129)]),
        ] {
            route.doc["managed_ids"] = invalid.clone();
            assert!(Route::validate(&route.doc).is_err(), "{invalid}");
        }
    }

    #[test]
    fn stable_request_replays_but_new_basis_or_parameters_do_not() {
        let route = route();
        let ws = std::env::temp_dir();
        let work_id = route.doc["work_id"].as_str().unwrap();
        let work = Selection::parse(Some(work_id)).unwrap();
        let basis = json!({"head":"old","dirty_fingerprint":"one"});
        let request = route
            .request(
                &ws,
                work,
                Some("overall"),
                "run checks",
                Some(&basis),
                None,
                None,
                true,
                900,
            )
            .unwrap();
        assert_eq!(request["timeout_s"], 90);
        assert_eq!(
            request,
            route
                .request(
                    &ws,
                    work,
                    Some("overall"),
                    "run checks",
                    Some(&basis),
                    None,
                    None,
                    true,
                    90
                )
                .unwrap()
        );
        let other = route
            .request(
                &ws,
                work,
                Some("overall"),
                "run checks",
                Some(&json!({"head":"new"})),
                None,
                None,
                true,
                90,
            )
            .unwrap();
        assert_ne!(request["request_id"], other["request_id"]);
        assert!(route
            .request(
                &ws,
                Selection::Default,
                Some("overall"),
                "run checks",
                Some(&basis),
                None,
                None,
                true,
                90
            )
            .is_err());
    }

    #[test]
    fn publishing_is_atomic_idempotent_and_rejects_parameter_changes() {
        let dir = std::env::temp_dir().join(format!("cord-public-request-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let path = dir.join("request.json");
        let _ = fs::remove_file(&path);
        publish(&path, &json!({"a":1})).unwrap();
        publish(&path, &json!({"a":1})).unwrap();
        assert!(publish(&path, &json!({"a":2})).is_err());
        assert_eq!(read(&path).unwrap(), json!({"a":1}));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_matching_native_event_can_supply_the_response() {
        let root =
            std::env::temp_dir().join(format!("cord-public-response-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ws = root.join("work");
        let prefix = root.join("prefix");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&prefix).unwrap();
        let task = format!("work-{}", "c".repeat(32));
        let work = Selection::parse(Some(&task)).unwrap();
        let request = json!({"route_id":"route", "request_id":"initial", "request_sha256":"hash",
            "id":"overall", "command":"true", "basis":{"head":"first"}, "work_id":task});
        let mut receipt = json!({"kind":crate::verify_record::KIND, "result":"pass", "tier":"declared",
            "command":"true", "id":"overall", "basis":request["basis"], "verification_request_id":"initial",
            "exit_code":0,"output_sha256":format!("sha256:{}", "0".repeat(64)), "output_tail":"trusted output",
            "duration_ms":1,"ran_at":"2026-10-05T00:00:00Z","timed_out":false,"cancelled":false,"pipefail":true,"signal":null});
        verification_events::record_for_work(
            &prefix,
            &ws,
            &mut receipt,
            "2026-10-05T00:00:00Z",
            work,
        );
        assert_eq!(receipt["recording"]["status"], "recorded");
        let response = json!({"schema":RESPONSE,"route_id":"route","request_id":"initial",
            "request_sha256":"hash","receipt":receipt});
        assert!(validate_response(&prefix, &ws, &request, &response).is_ok());
        for key in ["route_id", "request_id", "request_sha256"] {
            let mut forged = response.clone();
            forged[key] = json!("different");
            assert!(
                validate_response(&prefix, &ws, &request, &forged).is_err(),
                "{key}"
            );
        }
        for (key, value) in [
            ("verification_request_id", json!("other")),
            ("basis", json!({"head":"new"})),
            ("output_tail", json!("invented output")),
            ("cancelled", json!(true)),
            ("timed_out", json!(true)),
        ] {
            let mut forged = response.clone();
            forged["receipt"][key] = value;
            assert!(
                validate_response(&prefix, &ws, &request, &forged).is_err(),
                "{key}"
            );
        }
        let mut unrelated = request.clone();
        unrelated["work_id"] = json!(format!("work-{}", "d".repeat(32)));
        assert!(validate_response(&prefix, &ws, &unrelated, &response).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
