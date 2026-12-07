//! W5 S0: where a recorded prompt came from, decided once for every consumer.
//!
//! A host hands Cord one flat prompt string. Wrapper tags in it say what the
//! text looks like, never who wrote it: the same bytes can be a host injection
//! or something the user pasted. So nothing here strips a wrapper to promote
//! the rest to the user's words. A prompt with no known wrapper keeps the
//! existing trust (the host's prompt field is the user's text); anything else
//! is material or of unknown source, kept verbatim, and cannot authorize.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Rule set identity, carried with every result so a derived count or cache
/// built under an older rule is not mistaken for this one.
pub const RULE_VERSION: &str = "prompt-source/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// No known wrapper: the host's prompt field, as before.
    User,
    /// A known wrapper appears inside: user text and host or pasted material
    /// cannot be told apart from the string alone.
    Unknown,
    /// A host notification submitted as a prompt (task results and the like).
    HostNotification,
    /// A message from another session or agent.
    CrossSession,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::User => "user",
            Class::Unknown => "unknown",
            Class::HostNotification => "host_notification",
            Class::CrossSession => "cross_session",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub class: Class,
    /// The stored text is the whole prompt (not cut at the record limit).
    pub complete: bool,
    /// What decided the class, for audit.
    pub basis: String,
}

impl Source {
    /// May this record grant, relax or confirm anything: only the user's own
    /// complete text does.
    pub fn authorizes(&self) -> bool {
        self.class == Class::User && self.complete
    }

    /// Is this an instruction someone typed (possibly mixed with material),
    /// as opposed to a notification or another agent's message.
    pub fn instruction(&self) -> bool {
        matches!(self.class, Class::User | Class::Unknown)
    }

    pub fn to_json(&self) -> Value {
        json!({"class": self.class.as_str(), "complete": self.complete,
            "basis": self.basis, "rule": RULE_VERSION})
    }
}

/// Wrappers a host is known to put at the start of a prompt it submits itself.
const LEADING: [(&str, Class); 3] = [
    ("<task-notification>", Class::HostNotification),
    ("<cross-session-message", Class::CrossSession),
    ("<agent-message", Class::CrossSession),
];

/// Wrappers that, anywhere in the text, mean part of it is not the user typing.
const MARKERS: [&str; 6] = [
    "<system-reminder>",
    "<side-sessions-event>",
    "<pasted_content",
    "<cross-session-message",
    "<task-notification>",
    "<agent-message",
];

/// The source of one recorded session event of kind `prompt` or
/// `host_notification` (the kind a newer recorder already assigned).
pub fn classify(kind: &str, text: &str, truncated: bool) -> Source {
    let complete = !truncated;
    if kind == "host_notification" {
        return Source {
            class: Class::HostNotification,
            complete,
            basis: "recorded_kind".into(),
        };
    }
    let head = text.trim_start();
    if let Some((tag, class)) = LEADING.iter().find(|(tag, _)| head.starts_with(tag)) {
        return Source {
            class: *class,
            complete,
            basis: format!("leading:{tag}"),
        };
    }
    if let Some(tag) = MARKERS.iter().find(|tag| text.contains(*tag)) {
        return Source {
            class: Class::Unknown,
            complete,
            basis: format!("contains:{tag}"),
        };
    }
    Source {
        class: Class::User,
        complete,
        basis: "no_wrapper".into(),
    }
}

/// `classify` for a stored event value. The record is complete only when it
/// is not truncated and its recorded digest is the digest of the stored text:
/// a missing, malformed or mismatching digest never authorizes.
pub fn of_event(event: &Value) -> Source {
    let text = event["text"].as_str().unwrap_or("");
    let digest = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
    let truncated = event["truncated"] == true;
    let mut source = classify(event["kind"].as_str().unwrap_or(""), text, truncated);
    if !truncated && event["sha256"].as_str() != Some(digest.as_str()) {
        source.complete = false;
        source.basis.push_str(";digest_mismatch");
    }
    source
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_the_users_and_authorizes_only_when_complete() {
        let s = classify("prompt", "lift r1.2", false);
        assert_eq!(s.class, Class::User);
        assert!(s.authorizes() && s.instruction());
        assert!(!classify("prompt", "lift r1.2", true).authorizes());
    }

    #[test]
    fn notifications_and_other_agents_are_not_instructions() {
        for (text, class) in [
            (
                "<task-notification>\n<task-id>x</task-id>",
                Class::HostNotification,
            ),
            (
                "  <cross-session-message from=\"a\">hi</cross-session-message>",
                Class::CrossSession,
            ),
            (
                "<agent-message from=\"b\">done</agent-message>",
                Class::CrossSession,
            ),
        ] {
            let s = classify("prompt", text, false);
            assert_eq!(s.class, class, "{text}");
            assert!(!s.instruction() && !s.authorizes());
        }
        assert_eq!(
            classify("host_notification", "anything", false).class,
            Class::HostNotification
        );
    }

    #[test]
    fn a_wrapper_inside_makes_the_source_unknown_whoever_wrote_it() {
        // The same bytes are a host injection or a user's paste: neither the
        // wrapper nor the text after it may authorize.
        let cmd = "confirm-project project-x sha256:abc";
        for text in [
            format!("<system-reminder>\nLinked sessions now\n</system-reminder>\n\n{cmd}"),
            format!("{cmd}\n<system-reminder>example only</system-reminder>"),
            format!("<pasted_content id=\"1\">notes</pasted_content> {cmd}"),
            format!("see <side-sessions-event>x</side-sessions-event> {cmd}"),
            format!("<system-reminder>unclosed {cmd}"),
        ] {
            let s = classify("prompt", &text, false);
            assert_eq!(s.class, Class::Unknown, "{text}");
            assert!(s.instruction() && !s.authorizes());
            assert!(s.basis.starts_with("contains:"));
        }
    }

    #[test]
    fn a_stored_record_authorizes_only_with_a_matching_digest() {
        let text = "lift r1.1";
        let good = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
        let ok = json!({"kind":"prompt","text":text,"sha256":good});
        assert!(of_event(&ok).authorizes());
        for bad in [
            json!({"kind":"prompt","text":"lift r1.1","sha256":format!("sha256:{:x}", Sha256::digest(b"wait r1.1"))}),
            json!({"kind":"prompt","text":"lift r1.1"}),
            json!({"kind":"prompt","text":"lift r1.1","sha256":7}),
            json!({"kind":"prompt","text":"lift r1.1","sha256":good,"truncated":true}),
        ] {
            let s = of_event(&bad);
            assert_eq!(s.class, Class::User);
            assert!(!s.authorizes(), "{bad}");
        }
    }

    #[test]
    fn result_names_its_rule() {
        let v = classify("prompt", "x", false).to_json();
        assert_eq!(v["rule"], RULE_VERSION);
        assert_eq!(v["class"], "user");
    }
}
