//! Installer-trusted bootstrap, not a self-authenticating runtime.
//! No stdin reads, state writes, cache, PATH target selection or session logic.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{self, Command},
};

const NATIVE_ERROR: &str =
    "native hot-path artifact is missing or its digest is invalid; reinstall from the pack";
const MANIFEST_ERROR: &str = "native artifact disagrees with installed manifest";

fn regular_file(path: &Path) -> io::Result<fs::File> {
    // Nonblocking prevents a raced-in FIFO from hanging bootstrap; no-follow
    // preserves the existing refusal of symlinked native/sidecar artifacts.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not regular"));
    }
    Ok(file)
}

fn metadata_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    // Installation metadata is not continuation/history. Oversize, incomplete
    // or failed reads are refusal, never a valid-prefix fallback.
    regular_file(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "metadata too large",
        ));
    }
    Ok(bytes)
}

fn digest_reader(mut reader: impl Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
}

fn sidecar(bytes: &[u8]) -> Option<&str> {
    // Match shell command-substitution newline trimming, not trim_whitespace.
    let value = std::str::from_utf8(bytes).ok()?.trim_end_matches('\n');
    (value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then_some(value)
}

/// The verified native and its digest; the digest is handed to the native so
/// the process knows which generation it is, whatever the disk says later.
fn verify(bin: &Path) -> Result<(PathBuf, String), &'static str> {
    let target = bin.join("cord-plg-native");
    let raw = metadata_bytes(&bin.join("cord-plg-native.sha256")).map_err(|_| NATIVE_ERROR)?;
    let expected = sidecar(&raw).ok_or(NATIVE_ERROR)?;
    let actual = digest_reader(regular_file(&target).map_err(|_| NATIVE_ERROR)?)
        .map_err(|_| NATIVE_ERROR)?;
    if actual != expected {
        return Err(NATIVE_ERROR);
    }
    let root = bin.parent().ok_or(MANIFEST_ERROR)?;
    let manifest = root.join("manifest.json");
    match fs::symlink_metadata(&manifest) {
        Ok(_) => {
            let bytes = metadata_bytes(&manifest).map_err(|_| MANIFEST_ERROR)?;
            let value = cord_plg_kernel::checkpoint_format::parse_exact(&bytes)
                .map_err(|_| MANIFEST_ERROR)?;
            if value.get("native_hotpath_sha256").and_then(Value::as_str) != Some(expected) {
                return Err(MANIFEST_ERROR);
            }
        }
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && matches!(fs::symlink_metadata(root.join("owner")),
                    Err(owner_error) if owner_error.kind() == io::ErrorKind::NotFound) =>
        {
            // A source pack has no installed manifest. An installed prefix
            // with an owner marker may never use this source-pack exception.
        }
        Err(_) => return Err(MANIFEST_ERROR),
    }
    Ok((target, expected.to_owned()))
}

fn failure(
    command: &OsString,
    json_mode: bool,
    verbose: bool,
    prefix: &OsString,
    reason: &str,
) -> ! {
    if json_mode {
        let mut output = json!({
            "command": command.to_string_lossy(), "result": "failed", "reason": reason,
            "next": "human_action_required: ask the sender for a new complete pack",
            "human_action_required": true
        });
        if !prefix.is_empty() {
            output["prefix"] = json!(prefix.to_string_lossy());
        }
        println!("{output}");
    } else {
        let zh = env::var("CORD_PLG_LANG").as_deref() == Ok("zh");
        let product = if env::var("CORD_PLG_HUMAN_COMMAND").as_deref() == Ok("vcord") {
            "vcord"
        } else {
            "Cord"
        };
        let pack_error = reason.contains("digest");
        if zh {
            println!("✗ {product} 尚未就绪\n原因：{}\n下一步：human_action_required：请向发送者获取新的完整安装包",
                if pack_error { "安装包不完整或校验失败" } else { "安装未能完成安全检查" });
        } else {
            println!("✗ {product} is not ready\nReason: {}\nNext: human_action_required: ask the sender for a new complete pack",
                if pack_error { "The pack is incomplete or failed verification" } else { "Safety checks did not pass" });
        }
        if verbose {
            println!("result: failed\nreason: {reason}");
        }
    }
    process::exit(1)
}

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args == ["--version"] {
        println!("cord-plg-bootstrap {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args == ["--check"] {
        // Cold installer/doctor invoke this ONLY after independently hashing
        // this bootstrap. Reuse the exact metadata validator; never exec runtime.
        let result = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .ok_or(NATIVE_ERROR)
            .and_then(|bin| verify(&bin));
        if let Err(reason) = result {
            eprintln!("{reason}");
            process::exit(1);
        }
        return;
    }
    // These four fields affect error presentation only. Target and expected
    // digests are always resolved beside this executable, never from argv/env.
    if args.len() < 6
        || args[4] != "--"
        || !matches!(args[1].to_str(), Some("0" | "1"))
        || !matches!(args[2].to_str(), Some("0" | "1"))
    {
        eprintln!("invalid bootstrap invocation");
        process::exit(2);
    }
    let refuse =
        |reason| -> ! { failure(&args[0], args[1] == "1", args[2] == "1", &args[3], reason) };
    let executable = env::current_exe().unwrap_or_else(|_| refuse(NATIVE_ERROR));
    let bin = executable.parent().unwrap_or_else(|| refuse(NATIVE_ERROR));
    let (target, digest) = verify(bin).unwrap_or_else(|reason| refuse(reason));
    // Unix exec preserves stdin, argv boundaries, environment and downstream
    // exit/signal semantics. The existing hash/pathname race is not eliminated.
    // The verified digest travels with the process (W1 G1): the native binds
    // its installed generation to it, never to a manifest it reads later. Set
    // here, it overrides any value the caller's environment carried.
    let _error = Command::new(target)
        .args(&args[5..])
        .env(cord_plg_kernel::mcp::STARTUP_DIGEST_ENV, digest)
        .exec();
    refuse(NATIVE_ERROR);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sidecar_is_exact_except_trailing_newlines() {
        let digest = "a".repeat(64);
        for suffix in ["", "\n", "\n\n"] {
            assert_eq!(
                sidecar(format!("{digest}{suffix}").as_bytes()),
                Some(digest.as_str())
            );
        }
        for suffix in [" ", "\r\n", "\0", "\nextra"] {
            assert!(sidecar(format!("{digest}{suffix}").as_bytes()).is_none());
        }
        assert!(sidecar("A".repeat(64).as_bytes()).is_none());
    }
    #[test]
    fn digest_covers_all_bytes() {
        assert_eq!(
            digest_reader(&b"abc"[..]).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
    #[test]
    fn partial_read_error_is_not_eof() {
        struct Broken(bool);
        impl Read for Broken {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.0 {
                    return Err(io::Error::other("injected read failure"));
                }
                self.0 = true;
                out[0] = b'x';
                Ok(1)
            }
        }
        assert!(digest_reader(Broken(false)).is_err());
    }
}
