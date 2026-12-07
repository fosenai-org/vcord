//! Deterministic ledger contribution fold shared with the workshop adapter.
//! It owns no files, task selection, authorization or publication state.
use serde_json::Value;
use std::collections::{hash_map::Entry, HashMap};

#[allow(dead_code)] // Some readers need only facts; derived publishers also use keys.
pub enum Key<'a> {
    Checkpoint(&'a str),
    Claim(usize),
}

#[derive(Default)]
pub struct Facts {
    checkpoints: HashMap<String, Value>,
    claims: Vec<Value>,
}

impl Facts {
    pub(crate) fn from_parts(checkpoints: HashMap<String, Value>, claims: Vec<Value>) -> Self {
        Self {
            checkpoints,
            claims,
        }
    }
    pub(crate) fn parts(&self) -> (&HashMap<String, Value>, &Vec<Value>) {
        (&self.checkpoints, &self.claims)
    }
    // One classifier serves full reads, the disposable native view and the
    // workshop adapter; visitors observe changes without changing semantics.
    pub fn consume(
        &mut self,
        row: Value,
        collect_claims: bool,
        mut changed: impl FnMut(Key<'_>, Option<&Value>, &Value),
    ) {
        if row["kind"] == "checkpoint" {
            if let Some(digest) = row["capsule_sha256"].as_str().map(str::to_owned) {
                match self.checkpoints.entry(digest) {
                    Entry::Occupied(mut entry) => {
                        changed(Key::Checkpoint(entry.key()), Some(entry.get()), &row);
                        entry.insert(row);
                    }
                    Entry::Vacant(entry) => {
                        changed(Key::Checkpoint(entry.key()), None, &row);
                        entry.insert(row);
                    }
                }
            }
        } else if collect_claims
            && matches!(
                row["kind"].as_str(),
                Some(
                    "obligation_source"
                        | "requirement_backing"
                        | "requirement_interpretation"
                        | "requirement_claim_unbound"
                )
            )
        {
            let index = self.claims.len();
            self.claims.push(row);
            changed(Key::Claim(index), None, &self.claims[index]);
        }
    }

    pub fn into_parts(self) -> (HashMap<String, Value>, Vec<Value>) {
        (self.checkpoints, self.claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_checkpoint_last_wins_and_claim_occurrences_remain_ordered() {
        let mut facts = Facts::default();
        let claim = json!({"kind":"requirement_backing","relation":"r1.1","value":null});
        for row in [
            json!({"kind":"checkpoint","capsule_sha256":"a","ts":"old"}),
            claim.clone(),
            claim.clone(),
            json!({"kind":"checkpoint","capsule_sha256":"a","ts":"new"}),
            json!({"kind":"checkpoint"}),
            json!({"kind":"ignored"}),
        ] {
            facts.consume(row, true, |_, _, _| {});
        }
        let (checkpoints, claims) = facts.into_parts();
        assert_eq!(checkpoints.len(), 1);
        assert_eq!(checkpoints["a"]["ts"], "new");
        assert_eq!(claims, vec![claim.clone(), claim]);
    }

    #[test]
    fn navigation_does_not_start_collecting_claims() {
        let mut facts = Facts::default();
        for kind in [
            "obligation_source",
            "requirement_backing",
            "requirement_interpretation",
            "requirement_claim_unbound",
        ] {
            facts.consume(json!({"kind":kind}), false, |_, _, _| {
                panic!("unexpected contribution")
            });
        }
        assert!(facts.into_parts().1.is_empty());
    }
}
