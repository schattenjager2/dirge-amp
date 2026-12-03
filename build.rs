//! Stamps the build with what it was built from, for the sys-info pane:
//! the git commit (marked "+changes" if the working tree differed from
//! it) and the compiler's version. Outside a git checkout, the commit is
//! left out rather than guessed.

use std::process::Command;

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    let commit = run("git", &["rev-parse", "--short", "HEAD"]).map(|h| {
        // Tracked files changed since that commit (untracked ones aren't
        // built from).
        let dirty = Command::new("git").args(["diff", "--quiet", "HEAD", "--"]).status().is_ok_and(|s| s.code() == Some(1));
        if dirty { format!("{h}+changes") } else { h }
    });
    println!("cargo:rustc-env=DIRGE_COMMIT={}", commit.unwrap_or_default());
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    println!("cargo:rustc-env=DIRGE_RUSTC={}", run(&rustc, &["--version"]).unwrap_or_default());
    for p in [".git/HEAD", ".git/index", ".git/refs", "src", "shaders", "build.rs"] {
        println!("cargo:rerun-if-changed={p}");
    }
}
