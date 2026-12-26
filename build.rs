//! Takes the version from the nearest git tag (vX.Y.Z, set by CI on every merge to
//! main). Outside a git checkout it falls back to the version in Cargo.toml.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs");
    let described = Command::new("git")
        .args(["describe", "--tags", "--match", "v*"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok());
    let version = described.map_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")), |tag| tag.trim().to_string());
    println!("cargo:rustc-env=RANO_VERSION={version}");
}
