//! Test-only adapter. Not installed or dispatched as a production hook.
#[cfg(unix)]
fn main() {
    let wait = std::env::args()
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(500);
    let event = cord_plg_kernel::input::read_event(0, std::time::Duration::from_millis(wait));
    println!("{event}");
}

#[cfg(not(unix))]
fn main() {
    eprintln!("hook input migration currently supports Unix only");
    std::process::exit(2);
}
