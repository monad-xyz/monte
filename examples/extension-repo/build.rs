//! Stamp `EXTENSION_GIT_COMMIT` so the extension binaries log both Monte's
//! commit and this extension repo's commit at startup.

use std::path::{Path, PathBuf};
use std::process::Command;

const SOURCE_PATHS: [&str; 4] = ["src", "build.rs", "Cargo.toml", "Cargo.lock"];

fn main() {
    let commit = git_commit().unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=EXTENSION_GIT_COMMIT={commit}");
}

fn git_commit() -> Option<String> {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").ok()?);
    let root = PathBuf::from(git_in(&manifest_dir, &["rev-parse", "--show-toplevel"])?);
    watch_head(&root);
    for path in SOURCE_PATHS {
        let candidate = manifest_dir.join(path);
        if candidate.exists() {
            println!("cargo:rerun-if-changed={}", candidate.display());
        }
    }

    let hash = git_in(&root, &["rev-parse", "--short=12", "HEAD"])?;
    // `--no-optional-locks` keeps status from refreshing the index and racing
    // concurrent git commands.
    let mut status = vec!["--no-optional-locks", "status", "--porcelain", "--"];
    status.extend(SOURCE_PATHS);
    let dirty = !git_in(&manifest_dir, &status)?.is_empty();
    Some(if dirty { format!("{hash}-dirty") } else { hash })
}

fn watch_head(root: &Path) {
    let mut paths = vec![
        "HEAD".to_owned(),
        "logs/HEAD".to_owned(),
        "packed-refs".to_owned(),
    ];
    paths.extend(git_in(root, &["symbolic-ref", "-q", "HEAD"]));
    for path in paths {
        let Some(path) = git_in(root, &["rev-parse", "--git-path", &path]) else {
            continue;
        };
        let path = root.join(path);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn git_in(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}
