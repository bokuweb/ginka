//! Fetching the model's files, once.

use anyhow::{Context as _, Result, ensure};
use sha2::{Digest as _, Sha256};
use std::io::{Read as _, Write as _};
use std::path::Path;

/// The model, and the directory its files are kept in.
pub(super) const NAME: &str = "ruri-v3-30m";

/// Where its files are served from: one revision, never the latest.
const FROM: &str = "https://huggingface.co/cl-nagoya/ruri-v3-30m/resolve/\
                    24899e5de370b56d179604a007c0d727bf144504";

/// Each file with its size and SHA-256. A file is used only when it is exactly
/// this, whoever served it.
const FILES: [(&str, u64, &str); 3] = [
    (
        "config.json",
        1_323,
        "3230a8666ce50d245a0e68f5bff4682c419c541f1212ba001a497f327fb7a9e5",
    ),
    (
        "tokenizer.json",
        6_724_873,
        "0a94ac9a0a02c067bdef25b72ae9f4ee33f48f552e55988d444f6d25eeb1d062",
    ),
    (
        "model.safetensors",
        146_828_152,
        "e94155e342cbfc33280c345c6e2912905fb5de6e1a3adeb938f395aafd2f8832",
    ),
];

/// Whether every file is in `directory`. Each got its name only after it was
/// checked, so its size is enough to tell.
pub(super) fn is_here(directory: &Path) -> bool {
    FILES.iter().all(|(name, size, _)| {
        std::fs::metadata(directory.join(name)).is_ok_and(|file| file.len() == *size)
    })
}

/// Download what is missing from `directory`. `progress` is told how many
/// bytes of how many are here, and answers whether to go on.
pub(super) fn fetch(directory: &Path, progress: impl Fn(u64, u64) -> bool) -> Result<()> {
    if is_here(directory) {
        return Ok(());
    }
    let open = |name: &str| crate::acp_registry::open(&format!("{FROM}/{name}"));
    fetch_files(directory, &FILES, open, progress)
}

fn fetch_files(
    directory: &Path,
    files: &[(&str, u64, &str)],
    open: impl Fn(&str) -> Result<Box<dyn std::io::Read>>,
    progress: impl Fn(u64, u64) -> bool,
) -> Result<()> {
    std::fs::create_dir_all(directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    let total = files.iter().map(|(_, size, _)| size).sum();
    let mut done = 0;
    for (name, size, expected) in files {
        let file = directory.join(name);
        if std::fs::metadata(&file).is_ok_and(|file| file.len() == *size) {
            done += size;
            continue;
        }
        let part = directory.join(format!("{name}.part"));
        let mut kept = std::fs::File::create(&part)?;
        // One byte more than it should be is enough to know it is not it.
        let mut body = open(name)
            .with_context(|| format!("downloading {name} of {NAME}"))?
            .take(size + 1);
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let read = body
                .read(&mut buffer)
                .with_context(|| format!("downloading {name} of {NAME}"))?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
            kept.write_all(&buffer[..read])
                .with_context(|| format!("writing {}", part.display()))?;
            done += read as u64;
            ensure!(progress(done, total), "the download was stopped");
        }
        kept.sync_all()?;
        let found = format!("{:x}", hash.finalize());
        ensure!(
            found == *expected,
            "the {name} that was served is not the one expected: its SHA-256 is {found}"
        );
        std::fs::rename(&part, &file)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_file_is_kept_only_when_it_is_the_one_expected() {
        let dir = tempfile::tempdir().unwrap();
        let digest = format!("{:x}", Sha256::digest(b"weights"));
        let files = [("a.json", 7, digest.as_str())];
        let served =
            |body: &'static [u8]| move |_: &str| Ok(Box::new(body) as Box<dyn std::io::Read>);
        for wrong in [&b"weighty"[..], b"weight", b"weights and more"] {
            assert!(fetch_files(dir.path(), &files, served(wrong), |_, _| true).is_err());
            assert!(!dir.path().join("a.json").exists());
        }
        let seen = RefCell::new(Vec::new());
        fetch_files(dir.path(), &files, served(b"weights"), |done, total| {
            seen.borrow_mut().push((done, total));
            true
        })
        .unwrap();
        assert_eq!(seen.into_inner(), [(7, 7)]);
        assert_eq!(
            std::fs::read(dir.path().join("a.json")).unwrap(),
            b"weights"
        );
        // Here already: nothing is asked for.
        fetch_files(
            dir.path(),
            &files,
            |_| anyhow::bail!("no network"),
            |_, _| true,
        )
        .unwrap();
    }

    #[test]
    fn a_download_stops_when_it_is_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let digest = format!("{:x}", Sha256::digest(b"weights"));
        let files = [("a.json", 7, digest.as_str())];
        let open = |_: &str| Ok(Box::new(&b"weights"[..]) as Box<dyn std::io::Read>);
        assert!(fetch_files(dir.path(), &files, open, |_, _| false).is_err());
        assert!(!dir.path().join("a.json").exists());
    }
}
