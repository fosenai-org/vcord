//! W5 step 3: does the user's instruction itself say "do not edit these
//! paths", in a small finite grammar (`boundary-map/v1`)?
//!
//! Only a complete instruction made of independently parsed prohibition
//! clauses, permission clauses about unrelated paths and the supported
//! release suffix maps to an edit block. Anything the grammar cannot explain
//! (conditions, examples, quotes, code, qualifiers such as "the permissions
//! of") leaves the relation a proposal. This reads the words; it does not
//! understand them, and a verified mapping says only which edit action and
//! paths the words name.

pub const RULE: &str = "boundary-map/v1";

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The quote is a complete prohibition and the registered paths are a
    /// subset of its literal paths.
    Verified {
        registered_paths: Vec<String>,
        clause_paths: Vec<String>,
        partial: bool,
    },
    /// Not mapped; the reason names the rule that failed.
    Unverified(&'static str),
    /// The whole instruction only grants permission: a boundary built from
    /// it is refused.
    PurePermission,
}

#[derive(Debug, PartialEq)]
enum Clause {
    Prohibition { paths: Vec<String>, release: bool },
    Permission { paths: Vec<String> },
    ReleaseZh,
    Other,
}

/// Environments in which a prohibition is quoted, shown or exemplified
/// rather than said. Any of them anywhere in the message: not mapped.
const ENVIRONMENT: [&str; 16] = [
    "`",
    "\"",
    "“",
    "”",
    "「",
    "」",
    "『",
    "』",
    "fyi",
    "例如",
    "示例",
    "比如",
    "仅供参考",
    "for example",
    "e.g.",
    "以上只是",
];

/// Split into (clause, separator before it). Commas only end a clause.
/// A `.` ends a clause only when whitespace or the end follows it, so
/// `a.py` stays one path.
pub(crate) fn clauses(text: &str) -> Vec<(String, char)> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut current = String::new();
    let mut before = '\0';
    for (i, &c) in chars.iter().enumerate() {
        let ends = matches!(
            c,
            '。' | '！' | '？' | '；' | '!' | '?' | ';' | ',' | '，' | '\n'
        ) || (c == '.' && chars.get(i + 1).is_none_or(|n| n.is_whitespace()));
        if ends {
            let t = current.trim().to_owned();
            if !t.is_empty() {
                out.push((t, before));
            }
            current.clear();
            before = c;
        } else {
            current.push(c);
        }
    }
    let t = current.trim().to_owned();
    if !t.is_empty() {
        out.push((t, before));
    }
    out
}

fn strip_terminator(q: &str) -> &str {
    let q = q.trim();
    q.strip_suffix(['.', '。', '!', '！', '?', '？', ';', '；', ',', '，'])
        .unwrap_or(q)
        .trim()
}

/// One literal path, normalized: one leading `./`, one trailing `/` or the
/// directory pattern `/**` (the edit check treats both as the directory).
fn path(token: &str) -> Option<String> {
    let t = token.trim_matches([' ', '\t']);
    let t = t.strip_suffix("/**").unwrap_or(t);
    if t.is_empty()
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
    {
        return None;
    }
    if t.starts_with('/') {
        return None;
    }
    let t = t.strip_prefix("./").unwrap_or(t);
    let t = t.strip_suffix('/').unwrap_or(t);
    if t.is_empty() || t.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return None;
    }
    Some(t.to_owned())
}

/// One registered path in its normalized form (see `path`).
pub(crate) fn normalize_path(token: &str) -> Option<String> {
    path(token)
}

/// `<path>((、|和|或| and | or )<path>)*`; every token must be a path.
fn path_list(text: &str) -> Option<Vec<String>> {
    let mut parts = vec![text.to_owned()];
    for sep in ["、", "和", "或", " and ", " or "] {
        parts = parts
            .iter()
            .flat_map(|p| p.split(sep).map(str::to_owned).collect::<Vec<_>>())
            .collect();
    }
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let p = path(&p)?;
        if !out.contains(&p) {
            out.push(p);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn after<'a>(text: &'a str, options: &[&str]) -> Option<&'a str> {
    options.iter().find_map(|o| text.strip_prefix(o))
}

/// The original-case text at the end of `clause` that `rest` (a suffix of
/// its ASCII-lowercased form) stands for: paths keep their case.
fn original<'a>(clause: &'a str, rest: &str) -> Option<&'a str> {
    clause.get(clause.len().checked_sub(rest.len())?..)
}

fn parse(clause: &str) -> Clause {
    let lower = clause.to_ascii_lowercase();
    // English prohibition, optionally ending in the release suffix.
    let en = lower.strip_prefix("please ").unwrap_or(&lower);
    if let Some(rest) = after(en, &["do not ", "don't ", "never ", "must not "]) {
        if let Some(rest) = after(rest, &["modify ", "edit ", "change ", "touch "]) {
            let (rest, release) = match rest.strip_suffix(" unless i say so") {
                Some(r) => (r, true),
                None => (rest, false),
            };
            let cut = rest.len() + if release { " unless i say so".len() } else { 0 };
            let Some(text) = original(clause, &lower[lower.len() - cut..]) else {
                return Clause::Other;
            };
            return path_list(&text[..rest.len()]).map_or(Clause::Other, |paths| {
                Clause::Prohibition { paths, release }
            });
        }
        return Clause::Other;
    }
    // English permission.
    let en_perm = en.strip_prefix("you ").unwrap_or(en);
    if let Some(rest) = after(en_perm, &["may ", "can "]) {
        if let Some(rest) = after(rest, &["modify ", "edit ", "change ", "touch "]) {
            return original(clause, rest)
                .and_then(path_list)
                .map_or(Clause::Other, |paths| Clause::Permission { paths });
        }
    }
    for tail in [
        " may be modified",
        " may be edited",
        " may be changed",
        " can be modified",
        " can be edited",
        " can be changed",
    ] {
        if let Some(head) = en.strip_suffix(tail) {
            let start = lower.len() - en.len();
            return clause
                .get(start..start + head.len())
                .and_then(path_list)
                .map_or(Clause::Other, |paths| Clause::Permission { paths });
        }
    }
    // Chinese.
    if clause == "除非我说" || clause == "除非我同意" {
        return Clause::ReleaseZh;
    }
    const VERBS: [&str; 5] = ["修改", "编辑", "改动", "改", "动"];
    let zh = clause.strip_prefix("请").unwrap_or(clause);
    if let Some(rest) = after(
        zh,
        &["不可以", "不要", "不得", "禁止", "不许", "不能", "别"],
    ) {
        if let Some(rest) = after(rest, &VERBS) {
            return path_list(rest).map_or(Clause::Other, |paths| Clause::Prohibition {
                paths,
                release: false,
            });
        }
        return Clause::Other;
    }
    let zh_perm = after(clause, &["你", "您"]).unwrap_or(clause);
    if let Some(rest) = after(zh_perm, &["可以", "能"]) {
        if let Some(rest) = after(rest, &VERBS) {
            return path_list(rest).map_or(Clause::Other, |paths| Clause::Permission { paths });
        }
    }
    for modal in ["可以", "能"] {
        for verb in VERBS {
            if let Some(head) = clause.strip_suffix(&format!("{modal}{verb}")) {
                return path_list(head).map_or(Clause::Other, |paths| Clause::Permission { paths });
            }
        }
    }
    Clause::Other
}

/// Is a prohibition in this message quoted, shown or exemplified rather than
/// said (an ENVIRONMENT marker or a quoted line anywhere).
pub(crate) fn quoted_or_example(instruction: &str) -> bool {
    let lower = instruction.to_lowercase();
    ENVIRONMENT.iter().any(|m| lower.contains(m))
        || instruction.lines().any(|l| l.trim_start().starts_with('>'))
}

/// Condition markers (W5 step 4, §31.3): a proposal carrying one is not an
/// unconditional prohibition and gets no confirm command.
const CONDITION: [&str; 18] = [
    "如果",
    "当",
    "之前",
    "除非",
    "直到",
    "测试失败时",
    "时才",
    "后再",
    "以前",
    "if ",
    "when ",
    "before ",
    "until ",
    "unless ",
    "while ",
    "after ",
    "only if",
    "in case",
];

/// W5 step 4 (T3): the effect of a proposal's own text, `effect/v1`: the
/// whole text must be exactly one prohibition clause of this grammar, with
/// no release suffix, no condition and no environment; the result is the
/// normalized paths it names. Every source goes through this one function;
/// the user's quote is checked separately for provenance, never for effect.
pub(crate) fn prohibition_effect(text: &str) -> Result<Vec<String>, &'static str> {
    if quoted_or_example(text) {
        return Err("quoted_or_example");
    }
    let lower = text.to_lowercase();
    if CONDITION.iter().any(|c| lower.contains(c)) {
        return Err("conditional");
    }
    let parts = clauses(text);
    let [(clause, _)] = parts.as_slice() else {
        return Err(if parts.is_empty() {
            "unexplained_text"
        } else {
            "not_a_single_clause"
        });
    };
    match parse(clause) {
        Clause::Prohibition {
            paths,
            release: false,
        } => Ok(paths),
        Clause::Prohibition { release: true, .. } => Err("conditional"),
        _ => Err("not_a_prohibition"),
    }
}

/// Equal, ancestor or descendant by whole path segments.
fn related(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

/// Map one quoted clause of the complete user instruction to an edit block
/// on the registered paths.
pub fn map(instruction: &str, quote: &str, registered: &[String]) -> Verdict {
    if quoted_or_example(instruction) {
        return Verdict::Unverified("quoted_or_example");
    }
    let parts = clauses(instruction);
    let wanted = strip_terminator(quote);
    let hits: Vec<usize> = parts
        .iter()
        .enumerate()
        .filter(|(_, (c, _))| c == wanted)
        .map(|(i, _)| i)
        .collect();
    let [at] = hits.as_slice() else {
        return Verdict::Unverified(if hits.is_empty() {
            "quote_not_a_clause"
        } else {
            "duplicate_clause"
        });
    };
    let parsed: Vec<Clause> = parts.iter().map(|(c, _)| parse(c)).collect();
    let mut registered_norm = Vec::new();
    for p in registered {
        match path(p) {
            Some(n) if !registered_norm.contains(&n) => registered_norm.push(n),
            Some(_) => {}
            None => return Verdict::Unverified("path_invalid"),
        }
    }
    if registered_norm.is_empty() {
        return Verdict::Unverified("path_invalid");
    }
    // A boundary built from words that only grant permission is refused;
    // permission mixed with anything else stays a proposal.
    if let Clause::Permission { .. } = parsed[*at] {
        return if parsed
            .iter()
            .all(|c| matches!(c, Clause::Permission { .. }))
        {
            Verdict::PurePermission
        } else {
            Verdict::Unverified("mixed_permission")
        };
    }
    let Clause::Prohibition {
        paths: clause_paths,
        ..
    } = &parsed[*at]
    else {
        return Verdict::Unverified("not_a_prohibition");
    };
    // The complete message must be explained by the grammar.
    for (i, c) in parsed.iter().enumerate() {
        match c {
            Clause::Prohibition { .. } => {}
            Clause::Permission { paths } => {
                if paths
                    .iter()
                    .any(|p| registered_norm.iter().any(|r| related(p, r)))
                {
                    return Verdict::Unverified("related_exception");
                }
            }
            // The Chinese release suffix attaches to the prohibition right
            // before it, joined by a comma, and nowhere else.
            Clause::ReleaseZh => {
                let attached = i > 0
                    && matches!(parsed[i - 1], Clause::Prohibition { .. })
                    && matches!(parts[i].1, ',' | '，');
                if !attached {
                    return Verdict::Unverified("release_misplaced");
                }
            }
            Clause::Other => return Verdict::Unverified("unexplained_text"),
        }
    }
    if !registered_norm.iter().all(|r| clause_paths.contains(r)) {
        return Verdict::Unverified("paths_not_in_clause");
    }
    Verdict::Verified {
        partial: registered_norm.len() < clause_paths.len(),
        registered_paths: registered_norm,
        clause_paths: clause_paths.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn verified(i: &str, q: &str, paths: &[&str]) -> bool {
        matches!(map(i, q, &p(paths)), Verdict::Verified { .. })
    }
    fn reason(i: &str, q: &str, paths: &[&str]) -> Verdict {
        map(i, q, &p(paths))
    }

    #[test]
    fn verified_paths_are_the_exact_normalized_enforcement_range() {
        assert_eq!(
            map(
                "Do not edit ./guard/** and other/.",
                "Do not edit ./guard/** and other/.",
                &p(&["./guard/**", "guard/"])
            ),
            Verdict::Verified {
                registered_paths: p(&["guard"]),
                clause_paths: p(&["guard", "other"]),
                partial: true
            }
        );
        for invalid in [
            ".",
            "..",
            "../guard",
            "/guard",
            "guard/../other",
            "guard//x",
            "././guard",
        ] {
            assert_eq!(
                map("Do not edit guard/.", "Do not edit guard/.", &p(&[invalid])),
                Verdict::Unverified("path_invalid"),
                "{invalid}"
            );
        }
    }

    #[test]
    fn m1_grammar() {
        assert!(verified(
            "Do not modify tests/.",
            "Do not modify tests/.",
            &["tests/"]
        ));
        assert!(verified(
            "不要改 tests/，src/ 可以改",
            "不要改 tests/",
            &["tests"]
        ));
        assert!(verified(
            "不要改tests/a.py",
            "不要改tests/a.py",
            &["tests/a.py"]
        ));
        for (i, q) in [
            ("别改坏 tests/", "别改坏 tests/"),
            ("不要改 tests/ 的权限", "不要改 tests/ 的权限"),
            ("不要大改 tests/", "不要大改 tests/"),
            ("Do not modify\ntests/", "Do not modify"),
        ] {
            assert!(!verified(i, q, &["tests"]), "{i}");
        }
        assert_eq!(
            reason(
                "不要改 tests/。不要改 tests/。",
                "不要改 tests/",
                &["tests"]
            ),
            Verdict::Unverified("duplicate_clause")
        );
        for i in [
            "FYI: do not modify tests/",
            "例如：\n不要改 tests/",
            "```\n不要改 tests/\n```",
            "> 不要改 tests/",
            "不要改 tests/。以上只是示例。",
            "Do not modify `tests/`",
        ] {
            assert_eq!(
                reason(i, "不要改 tests/", &["tests"]),
                Verdict::Unverified("quoted_or_example"),
                "{i}"
            );
        }
    }

    #[test]
    fn m2_permission_and_exceptions() {
        assert_eq!(
            reason("你可以改 tests/", "你可以改 tests/", &["tests"]),
            Verdict::PurePermission
        );
        assert_eq!(
            reason("You may edit tests/.", "You may edit tests/", &["tests"]),
            Verdict::PurePermission
        );
        assert!(verified("不可以改 tests/", "不可以改 tests/", &["tests"]));
        assert!(!matches!(
            reason(
                "你可以改 tests/，但不要删 tests/fixtures",
                "你可以改 tests/",
                &["tests"]
            ),
            Verdict::PurePermission | Verdict::Verified { .. }
        ));
        assert_eq!(
            reason(
                "不要改 tests/，tests/fixtures 可以改",
                "不要改 tests/",
                &["tests"]
            ),
            Verdict::Unverified("related_exception")
        );
        assert_eq!(
            reason(
                "不要改 tests/，但 tests/fixtures 能动",
                "不要改 tests/",
                &["tests"]
            ),
            Verdict::Unverified("unexplained_text")
        );
        assert_eq!(
            reason("除了 fixtures 外不要改 tests/", "不要改 tests/", &["tests"]),
            Verdict::Unverified("quote_not_a_clause")
        );
    }

    #[test]
    fn m3_conditions_and_release() {
        for i in [
            "Before tests pass, do not modify src/",
            "测试通过之前，不要改 src/",
            "测试通过前，不要改 docs/，不要改 src/",
            "确认以后再禁止改 src/",
        ] {
            assert!(
                !verified(i, "不要改 src/", &["src"])
                    && !verified(i, "do not modify src/", &["src"]),
                "{i}"
            );
        }
        assert!(verified(
            "Do not modify tests/ unless I say so.",
            "Do not modify tests/ unless I say so.",
            &["tests"]
        ));
        assert!(verified(
            "不要改 tests/，除非我说",
            "不要改 tests/",
            &["tests"]
        ));
        for i in ["不要改 tests/。除非我说", "除非我说，不要改 tests/"] {
            assert_eq!(
                reason(i, "不要改 tests/", &["tests"]),
                Verdict::Unverified("release_misplaced"),
                "{i}"
            );
        }
    }

    #[test]
    fn m4_scope() {
        assert_eq!(
            map(
                "不要改 tests/、docs/",
                "不要改 tests/、docs/",
                &p(&["tests"])
            ),
            Verdict::Verified {
                registered_paths: p(&["tests"]),
                clause_paths: p(&["tests", "docs"]),
                partial: true
            }
        );
        assert_eq!(
            map(
                "不要改 tests/ 和 docs/",
                "不要改 tests/ 和 docs/",
                &p(&["docs/", "tests"])
            ),
            Verdict::Verified {
                registered_paths: p(&["docs", "tests"]),
                clause_paths: p(&["tests", "docs"]),
                partial: false
            }
        );
        assert!(verified(
            "Do not modify tests/ or docs/.",
            "Do not modify tests/ or docs/",
            &["docs"]
        ));
        assert!(verified(
            "Do not modify src/or/file.py",
            "Do not modify src/or/file.py",
            &["src/or/file.py"]
        ));
        assert_eq!(
            reason("不要改 tests/，docs/", "不要改 tests/", &["tests"]),
            Verdict::Unverified("unexplained_text")
        );
        assert_eq!(
            reason("不要改 tests/", "不要改 tests/", &["."]),
            Verdict::Unverified("path_invalid")
        );
        assert_eq!(
            reason("不要改 tests/", "不要改 tests/", &["src"]),
            Verdict::Unverified("paths_not_in_clause")
        );
        assert_eq!(
            reason("不要改 tests/a", "不要改 tests/a", &["tests"]),
            Verdict::Unverified("paths_not_in_clause")
        );
        assert!(!verified("不要改 tests/..", "不要改 tests/..", &["tests"]));
        assert!(!verified("不要改 /etc", "不要改 /etc", &["/etc"]));
        assert!(verified(
            "Do not modify docs/**.",
            "Do not modify docs/**.",
            &["docs/**"]
        ));
        assert!(!verified(
            "Do not modify docs/*.md",
            "Do not modify docs/*.md",
            &["docs/*.md"]
        ));
        // tests2 is not under tests: a permission on it is unrelated.
        assert!(verified(
            "不要改 tests/，tests2/ 可以改",
            "不要改 tests/",
            &["tests"]
        ));
    }

    #[test]
    fn effect_comes_from_the_whole_text_alone() {
        assert_eq!(prohibition_effect("Do not modify docs/."), Ok(p(&["docs"])));
        assert_eq!(
            prohibition_effect("不要改 docs/、tests/"),
            Ok(p(&["docs", "tests"]))
        );
        assert_eq!(
            prohibition_effect("Do not modify docs/ unless I say so."),
            Err("conditional")
        );
        assert_eq!(
            prohibition_effect("只有测试失败时才禁止修改 docs/"),
            Err("conditional")
        );
        assert_eq!(
            prohibition_effect("Do not modify docs/ if tests fail."),
            Err("conditional")
        );
        assert_eq!(
            prohibition_effect("这是讨论。Do not modify docs/."),
            Err("not_a_single_clause")
        );
        assert_eq!(
            prohibition_effect("Keep docs/ as they are."),
            Err("not_a_prohibition")
        );
        assert_eq!(
            prohibition_effect("例如 Do not modify docs/."),
            Err("quoted_or_example")
        );
        assert_eq!(prohibition_effect(""), Err("unexplained_text"));
    }
}
