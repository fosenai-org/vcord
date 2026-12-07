use cord_plg_kernel::{
    checkpoint_format, checkpoint_prepare, session, work_selection::TaskContext,
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Output};

const NATIVE: &str = env!("CARGO_BIN_EXE_cord-plg-native");
const NOW: &str = "2026-01-01T00:00:00Z";
const SESSION: &str = "report-session";
const TEXT: &str = "First line\nSecond line 界\n";

struct Report {
    root: PathBuf,
    prefix: PathBuf,
    workspace: PathBuf,
    scope: Value,
    digest: String,
}

impl Drop for Report {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

impl Report {
    fn new() -> Self {
        let dir = Command::new("mktemp")
            .arg("-d")
            .arg(std::env::temp_dir().join("cord-report.XXXXXXXX"))
            .output()
            .unwrap();
        assert!(dir.status.success());
        let root = fs::canonicalize(String::from_utf8(dir.stdout).unwrap().trim()).unwrap();
        let mut report = Self {
            prefix: root.join("prefix"),
            workspace: root.join("repo"),
            root,
            scope: Value::Null,
            digest: checkpoint_format::digest(TEXT.as_bytes()),
        };
        fs::create_dir(&report.prefix).unwrap();
        fs::write(
            report.prefix.join("owner"),
            "kind=cord-plg-prefix\ninstaller=cord-plg-plg-0\n",
        )
        .unwrap();
        fs::create_dir(&report.workspace).unwrap();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture",
            ],
        ] {
            assert!(Command::new("git")
                .current_dir(&report.workspace)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        report.save("original");
        let task = report.task();
        report.scope = json!({"task_id":task.work_id, "capsule_sha256":task.anchor_digest(),"start":0,"end":2});
        session::open(
            &report.prefix,
            SESSION,
            report.workspace.to_str().unwrap(),
            "test",
            None,
            NOW,
        )
        .unwrap();
        session::record(&report.prefix, SESSION, &json!({"kind":"report_delivered",
            "channel":"tool_receipt","scope":report.scope,"report_sha256":report.digest,"text":TEXT}), NOW).unwrap();
        report
    }

    fn save(&self, stage: &str) {
        let fields = json!({"objective":"inspect a report","stage":stage,"next":"continue",
            "constraints":[],"unresolved":[],"evidenceRefs":[]});
        checkpoint_prepare::save_declared(
            &self.prefix,
            &self.workspace,
            &serde_json::to_vec(&fields).unwrap(),
            NOW,
            "agent",
        )
        .unwrap();
    }

    fn task(&self) -> TaskContext {
        TaskContext::select_readonly(&self.prefix, &self.workspace, None).unwrap()
    }

    fn run(&self, mut cmd: Command, args: &[&str]) -> Output {
        cmd.current_dir(&self.workspace)
            .env_remove("CORD_PLG_WORK_ID")
            .arg("--prefix")
            .arg(&self.prefix)
            .args(["--mode", "json"])
            .args(args)
            .output()
            .unwrap()
    }

    fn retrieve(&self, cmd: Command, success: bool) -> Value {
        let out = self.run(
            cmd,
            &["report", "--session", SESSION, "--report-id", &self.digest],
        );
        assert_eq!(
            out.status.success(),
            success,
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

#[test]
fn readonly_same_task_returns_exact_provision_without_repairing_the_cache() {
    let report = Report::new();
    let store = report.prefix.join("workspace-checkpoints");
    let cached = store.join(".task-generation-v1").join(format!(
        "{}.json",
        report.task().anchor_digest().trim_start_matches("sha256:")
    ));
    fs::remove_file(&cached).unwrap();
    #[cfg(target_os = "macos")]
    let cmd = {
        let mut cmd = Command::new("/usr/bin/sandbox-exec");
        cmd.arg("-D")
            .arg(format!("PREFIX={}", report.prefix.display()))
            .args([
                "-p",
                "(version 1)(allow default)(deny file-write* (subpath (param \"PREFIX\")))",
                NATIVE,
            ]);
        cmd
    };
    #[cfg(not(target_os = "macos"))]
    let cmd = Command::new(NATIVE);
    let got = report.retrieve(cmd, true);
    assert_eq!(got["text"], TEXT);
    assert_eq!(got["scope"], report.scope);
    assert_eq!(got["report_id"], report.digest);
    assert_eq!(got["read_only"], true);
    assert!(!cached.exists());
}

#[test]
fn unverifiable_selected_task_reports_the_selection_error() {
    let report = Report::new();
    let lock = report
        .prefix
        .join("workspace-checkpoints/.selection-scope-v1.lock");
    fs::remove_file(&lock).unwrap();
    symlink("absent-lock-target", &lock).unwrap();
    let got = report.retrieve(Command::new(NATIVE), false);
    assert!(
        got["reason"]
            .as_str()
            .unwrap()
            .starts_with("checkpoint_lock_unavailable:"),
        "{got}"
    );
    assert!(got.get("text").is_none());
}

#[test]
fn independent_default_task_cannot_retrieve_previous_tasks_report() {
    let report = Report::new();
    let fresh = report.run(Command::new(NATIVE), &["start", "--fresh"]);
    assert!(
        fresh.status.success(),
        "{}",
        String::from_utf8_lossy(&fresh.stdout)
    );
    report.save("independent work");
    assert_ne!(report.scope["task_id"], report.task().work_id);
    let got = report.retrieve(Command::new(NATIVE), false);
    assert_eq!(got["reason"], "report_task_mismatch");
    assert!(got.get("text").is_none());
}
