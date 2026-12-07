//! Execution facts in the existing native session, never another operation store.
use crate::{session, verification_events, work_selection::Selection};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub fn stamp() -> Option<u64> {
    let mut t = std::mem::MaybeUninit::<libc::timespec>::uninit();
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, t.as_mut_ptr()) } != 0 {
        return None;
    }
    let t = unsafe { t.assume_init() };
    u64::try_from(t.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(t.tv_nsec as u64)
}
fn domain() -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    // timens_offsets describes time_for_children; refuse a different current namespace.
    if std::fs::read_link("/proc/self/ns/time").ok()?
        != std::fs::read_link("/proc/self/ns/time_for_children").ok()?
    {
        return None;
    }
    domain_from(
        &boot,
        &std::fs::read_to_string("/proc/self/timens_offsets").ok()?,
    )
}
fn domain_from(boot: &str, offsets: &str) -> Option<String> {
    let mut clocks = offsets
        .lines()
        .map(str::split_whitespace)
        .filter(|row| row.clone().next() == Some("monotonic"));
    let mut row = clocks.next()?;
    row.next()?;
    let seconds = row.next()?.parse::<i64>().ok()?;
    let nanos = row.next()?.parse::<u32>().ok()?;
    (!boot.trim().is_empty()
        && nanos < 1_000_000_000
        && row.next().is_none()
        && clocks.next().is_none())
    .then(|| format!("linux-monotonic:{}:{seconds}:{nanos}", boot.trim()))
}
pub struct Attempt {
    prefix: PathBuf,
    pub sid: String,
    seed: Value,
    start: Option<u64>,
    clock: Option<String>,
}
impl Attempt {
    pub fn begin(
        prefix: &Path,
        ws: &Path,
        work: Selection<'_>,
        mut seed: Value,
        now: &str,
    ) -> Result<Self, String> {
        let sid = verification_events::source_id()?;
        let world = match seed["basis"]["workspace"].as_str() {
            Some(native_workspace) => PathBuf::from(native_workspace),
            None => verification_events::world(ws)?,
        };
        if let Some(id) = work.id() {
            seed["work_id"] = json!(id);
        }
        seed["execution_id"] = json!(sid);
        seed["kind"] = json!("verification_lifecycle");
        seed["schema"] = json!("cord-execution-lifecycle/v1");
        seed["ts"] = json!(now);
        session::open(
            prefix,
            &sid,
            world.to_str().ok_or("non-UTF8 world")?,
            "cord_mcp",
            Some("cord_mcp"),
            now,
        )?;
        let value = Self {
            prefix: prefix.into(),
            sid,
            seed,
            start: None,
            clock: None,
        };
        value.write("registered", Value::Null)?;
        Ok(value)
    }
    pub(crate) fn resume(prefix: &Path, sid: &str, seed: Value) -> Result<Self, String> {
        let value = Self {
            prefix: prefix.into(),
            sid: sid.into(),
            seed,
            start: None,
            clock: None,
        };
        value.write("registered", Value::Null)?;
        Ok(value)
    }
    pub(crate) fn cancellation_requested(&self) -> Result<bool, String> {
        if self.seed["local_continuation"] != true {
            return Ok(false);
        }
        crate::verification_continuation::cancelled(&self.prefix, &self.sid)
    }
    fn write(&self, phase: &str, detail: Value) -> Result<(), String> {
        let mut event = self.seed.clone();
        event["phase"] = json!(phase);
        event["detail"] = detail;
        event["request_id"] = json!(format!("interval:{}:{phase}", self.sid));
        event["request_sha256"] = json!(verification_events::digest(&event));
        if session::record(
            &self.prefix,
            &self.sid,
            &event,
            self.seed["ts"].as_str().unwrap(),
        )? != true
        {
            return Err("execution lifecycle was not recorded".into());
        }
        Ok(())
    }
    pub fn spawned(&mut self, pid: u32) -> Result<(), String> {
        self.clock = domain();
        self.start = stamp();
        self.write(
            "spawned",
            json!({"pid":pid,"start_ns":self.start,"clock_domain":self.clock}),
        )
    }
    pub fn finish(&self, cleanup: bool) -> Value {
        let clock = self.clock.as_ref().filter(|_| domain() == self.clock);
        json!({"clock_domain":clock,"start_ns":self.start,"end_ns":stamp(),"cleanup_confirmed":cleanup})
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn domains_bind_kernel_monotonic_offsets() {
        let zero = super::domain_from("boot-a\n", "monotonic 0 0\nboottime 7 0");
        assert_eq!(zero, super::domain_from("boot-a", "monotonic +0 000"));
        assert_ne!(zero, super::domain_from("boot-b", "monotonic 0 0"));
        assert_ne!(zero, super::domain_from("boot-a", "monotonic -1 0"));
        for bad in ["", "monotonic 0 1000000000", "monotonic 0 0\nmonotonic 0 0"] {
            assert_eq!(super::domain_from("boot-a", bad), None);
        }
    }
}
pub fn project<'a>(events: impl Iterator<Item = &'a Value>) -> Result<Value, String> {
    let mut rows = BTreeMap::<String, Value>::new();
    for e in events {
        let lifecycle =
            e["kind"] == "verification_lifecycle" && e["schema"] == "cord-execution-lifecycle/v1";
        let terminal = verification_events::is_execution(e);
        if !lifecycle && !terminal {
            continue;
        }
        let id = if terminal {
            &e["cord_verification"]["execution_id"]
        } else {
            &e["execution_id"]
        };
        let id = id.as_str().ok_or("execution identity missing")?.to_owned();
        let row = rows.entry(id.clone()).or_insert_with(|| json!({"execution_id":id,"work_id":e["work_id"],
            "basis":e["basis"],"command":e["command"],"verification_request_id":e["verification_request_id"],
            "registered":null,"spawned":null,"terminal":null,"interval":null}));
        for key in ["work_id", "command", "verification_request_id"] {
            if row[key] != e[key] {
                return Err("execution lifecycle binding differs".into());
            }
        }
        let phase = if terminal {
            "terminal"
        } else {
            e["phase"].as_str().ok_or("execution phase missing")?
        };
        if !matches!(phase, "registered" | "spawned" | "terminal") {
            return Err("unsupported execution phase".into());
        }
        let hash = json!(verification_events::digest(e));
        if !row[phase].is_null() && row[phase] != hash {
            return Err("duplicate execution phase differs".into());
        }
        row[phase] = hash;
        if phase == "spawned" {
            row["spawn"] = e["detail"].clone();
        }
        if terminal {
            row["interval"] = e["execution_interval"].clone();
        }
    }
    let (mut known, mut unknown) = (0u64, 0usize);
    for row in rows.values_mut() {
        let span = &row["interval"];
        let complete = row["registered"].is_string()
            && row["spawned"].is_string()
            && row["terminal"].is_string()
            && span["clock_domain"].is_string()
            && span["cleanup_confirmed"] == true
            && span["start_ns"] == row["spawn"]["start_ns"]
            && span["clock_domain"] == row["spawn"]["clock_domain"];
        let elapsed = complete
            .then(|| {
                span["end_ns"]
                    .as_u64()?
                    .checked_sub(span["start_ns"].as_u64()?)
            })
            .flatten();
        row["duration_ns"] = elapsed.map_or(Value::Null, |v| json!(v));
        if let Some(v) = elapsed {
            known = known.checked_add(v).ok_or("execution time overflow")?;
        } else {
            unknown += 1;
        }
    }
    Ok(
        json!({"schema":"cord-managed-execution/v1","scope":"native managed commands only; not whole-task cost",
        "attempts":rows.into_values().collect::<Vec<_>>(),"known_total_ns":known,"unknown_attempts":unknown,"complete":unknown == 0}),
    )
}
