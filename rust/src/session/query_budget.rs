//! A presentation query owns one budget across discovery, cached reads and
//! strict fallback. Nested readers share it; a new request gets a fresh budget.
//! This is cooperative work bounding, not a wall-clock or heap-size guarantee.
use super::*;

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ENTRIES: usize = 65536;
const MAX_LINE_BYTES: u64 = 8 * 1024 * 1024;

struct Budget {
    source: SourceBudget,
    failure: Cell<Option<&'static str>>,
}
thread_local! {
    static CURRENT: RefCell<Option<Rc<Budget>>> = const { RefCell::new(None) };
}

struct Scope;
impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.with(|slot| slot.replace(None));
    }
}

pub(crate) fn run<T>(read: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    within(MAX_BYTES, MAX_ENTRIES, read)
}

/// Catalog navigation inside an authorization request must consume that
/// request's remaining source allowance too. Reserve before each actual read
/// in this bounded scope, then transfer its debit, including failed reads.
/// Original-row reads occur outside this scope and are charged only once.
pub(super) fn from_source<T>(
    source: &SourceBudget,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    check()?;
    let outer = CURRENT.with(|slot| slot.borrow().clone());
    let bytes = outer.as_ref().map_or(source.remaining.get(), |b| {
        source.remaining.get().min(b.source.remaining.get())
    });
    let entries = outer.as_ref().map_or(source.entries.get(), |b| {
        source.entries.get().min(b.source.entries.get())
    });
    let inner = Rc::new(Budget {
        source: SourceBudget {
            remaining: Cell::new(bytes),
            entries: Cell::new(entries),
        },
        failure: Cell::new(None),
    });
    struct Restore(Option<Rc<Budget>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|slot| slot.replace(self.0.take()));
        }
    }
    CURRENT.with(|slot| slot.replace(Some(inner.clone())));
    let restore = Restore(outer.clone());
    let result = read();
    let used_bytes = bytes - inner.source.remaining.get();
    let used_entries = entries - inner.source.entries.get();
    source.reserve(used_bytes)?;
    source.entries.set(source.entries.get() - used_entries);
    if let Some(outer) = &outer {
        outer.source.reserve(used_bytes)?;
        outer
            .source
            .entries
            .set(outer.source.entries.get() - used_entries);
        if outer.failure.get().is_none() {
            outer.failure.set(inner.failure.get());
        }
    }
    drop(restore);
    match inner.failure.get() {
        Some(reason) => Err(reason.into()),
        None => result,
    }
}

fn within<T>(
    bytes: u64,
    entries: usize,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let existing = CURRENT.with(|slot| slot.borrow().clone());
    let (budget, _scope) = match existing {
        Some(budget) => (budget, None),
        None => {
            let budget = Rc::new(Budget {
                source: SourceBudget {
                    remaining: Cell::new(bytes),
                    entries: Cell::new(entries),
                },
                failure: Cell::new(None),
            });
            CURRENT.with(|slot| slot.replace(Some(budget.clone())));
            (budget, Some(Scope))
        }
    };
    check()?;
    let result = read();
    // Cache misses and best-effort publication may catch reader errors. A
    // budget failure cannot be washed into successful partial query results.
    match budget.failure.get() {
        Some(reason) => Err(reason.into()),
        None => result,
    }
}

pub(super) fn active() -> bool {
    CURRENT.with(|slot| slot.borrow().is_some())
}

pub(super) fn check() -> Result<(), String> {
    CURRENT.with(
        |slot| match slot.borrow().as_ref().and_then(|b| b.failure.get()) {
            Some(reason) => Err(reason.into()),
            None => Ok(()),
        },
    )
}

pub(super) fn fail(reason: &'static str) -> String {
    CURRENT.with(|slot| {
        if let Some(budget) = slot.borrow().as_ref() {
            if budget.failure.get().is_none() {
                budget.failure.set(Some(reason));
                crate::timing::count("session.query_budget_failures", 1);
            }
        }
    });
    reason.into()
}

pub(super) fn reserve(bytes: u64) -> Result<(), String> {
    check()?;
    let failed = CURRENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|b| b.source.reserve(bytes).is_err())
    });
    match failed {
        Some(true) => Err(fail("session_query_incomplete:byte_limit")),
        Some(false) => {
            crate::timing::count("session.query_reserved_bytes", bytes);
            Ok(())
        }
        None => Ok(()),
    }
}

pub(super) fn entry() -> Result<(), String> {
    check()?;
    let failed = CURRENT.with(|slot| slot.borrow().as_ref().map(|b| b.source.entry().is_err()));
    match failed {
        Some(true) => Err(fail("session_query_incomplete:entry_limit")),
        Some(false) => {
            crate::timing::count("session.query_entries", 1);
            Ok(())
        }
        None => Ok(()),
    }
}

pub(super) fn read_line(reader: &mut impl BufRead, line: &mut String) -> std::io::Result<usize> {
    check().map_err(std::io::Error::other)?;
    if !active() {
        return reader.read_line(line);
    }
    let count = reader.take(MAX_LINE_BYTES + 1).read_line(line)?;
    if count as u64 > MAX_LINE_BYTES {
        return Err(std::io::Error::other(fail(
            "session_query_incomplete:line_limit",
        )));
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_catalog_navigation_shares_remaining_budget_and_restores_outer() {
        let source = SourceBudget {
            remaining: Cell::new(10),
            entries: Cell::new(3),
        };
        from_source(&source, || {
            reserve(4)?;
            entry()
        })
        .unwrap();
        assert_eq!(source.remaining.get(), 6);
        assert_eq!(source.entries.get(), 2);
        assert!(from_source(&source, || {
            reserve(7).ok();
            Ok(())
        })
        .is_err());
        assert!(!active());
        within(8, 2, || {
            from_source(&source, || {
                reserve(5)?;
                entry()
            })?;
            assert_eq!(source.remaining.get(), 1);
            assert!(reserve(4).is_err());
            Ok(())
        })
        .unwrap_err();
        assert!(!active());
    }

    #[test]
    fn nested_fallback_shares_bytes_and_cannot_swallow_exhaustion() {
        let result = within(10, 5, || {
            reserve(6)?;
            assert!(run(|| reserve(5)).is_err());
            Ok("partial")
        });
        assert_eq!(result.unwrap_err(), "session_query_incomplete:byte_limit");
        assert!(within(10, 5, || reserve(10)).is_ok());
    }

    #[test]
    fn entry_budget_is_shared_and_new_thread_has_its_own_scope() {
        within(10, 1, || {
            entry()?;
            std::thread::spawn(|| within(10, 1, entry))
                .join()
                .unwrap()?;
            assert!(run(entry).is_err());
            Ok(())
        })
        .unwrap_err();
        assert!(!active());
    }

    #[test]
    fn panic_restores_scope() {
        let _ = std::panic::catch_unwind(|| within::<()>(10, 1, || panic!("fixture")));
        assert!(!active());
    }

    #[test]
    fn oversized_line_stops_before_allocating_the_remaining_source() {
        let data = vec![b'x'; (MAX_LINE_BYTES + 100) as usize];
        let mut reader = std::io::Cursor::new(data);
        let mut line = String::new();
        let result = run(|| {
            let _ = read_line(&mut reader, &mut line);
            Ok(())
        });
        assert_eq!(result.unwrap_err(), "session_query_incomplete:line_limit");
        assert_eq!(reader.position(), MAX_LINE_BYTES + 1);
    }

    #[test]
    fn real_source_reads_accumulate_across_files() {
        let t = super::super::tests::TestDirectory::new("query-budget");
        let line = b"{\"kind\":\"prompt\",\"text\":\"fixture\"}\n";
        for name in ["a", "b"] {
            let dir = t.path().join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("events.jsonl"), line).unwrap();
        }
        let result = within(line.len() as u64 * 2 - 1, 10, || {
            read_events_mode(&t.path().join("a"), true)?;
            read_events_mode(&t.path().join("b"), true)
        });
        assert_eq!(result.unwrap_err(), "session_query_incomplete:byte_limit");
        within(line.len() as u64 * 2, 10, || {
            read_events_mode(&t.path().join("a"), true)?;
            read_events_mode(&t.path().join("b"), true)
        })
        .unwrap();
    }

    #[test]
    fn cache_reads_share_budget_with_originals() {
        let t = super::super::tests::TestDirectory::new("query-cache-budget");
        let path = t.path().join("cache.json");
        write_cache(&path, &serde_json::json!({"count":1})).unwrap();
        let size = fs::metadata(&path).unwrap().len();
        let result = within(size, 10, || {
            assert!(read_cache(&path)?.is_some());
            // A caller treating exhaustion as a cache miss cannot restart it.
            assert!(read_cache(&path).is_err());
            Ok(())
        });
        assert_eq!(result.unwrap_err(), "session_query_incomplete:byte_limit");
    }

    #[test]
    fn hot_catalog_exhaustion_cannot_become_empty_success() {
        let t = super::super::tests::TestDirectory::new("query-catalog-budget");
        open(t.path(), "a", "/one", "test", None, "1").unwrap();
        unassigned_summary(t.path(), "/one").unwrap();
        let result = within(MAX_BYTES, 0, || unassigned_summary(t.path(), "/one"));
        assert_eq!(result.unwrap_err(), "session_query_incomplete:entry_limit");
        assert!(unassigned_summary(t.path(), "/one").is_ok());
    }
}
