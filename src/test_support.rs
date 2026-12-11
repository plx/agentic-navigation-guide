use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub(crate) fn cli_binary() -> &'static Path {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();

    BINARY
        .get_or_init(|| {
            if let Some(path) = std::env::var_os("CARGO_BIN_EXE_agentic-navigation-guide") {
                return PathBuf::from(path);
            }

            let test_executable = std::env::current_exe().expect("current binary test executable");
            let mut binary = profile_directory_of(&test_executable);
            binary.push(format!(
                "agentic-navigation-guide{}",
                std::env::consts::EXE_SUFFIX
            ));

            if !binary.is_file() {
                // Cargo exposes CARGO_BIN_EXE_* to integration tests and benches, not to
                // this binary crate's embedded unit tests. Reuse the active profile and
                // target directory when an ad hoc unit-test command has not built the CLI.
                let profile_directory = binary
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .expect("UTF-8 Cargo target profile directory");
                let cargo_profile = if profile_directory == "debug" {
                    "dev"
                } else {
                    profile_directory
                };
                let target_dir = binary
                    .parent()
                    .and_then(Path::parent)
                    .expect("binary below Cargo target profile directory");
                let output = Command::new(env!("CARGO"))
                    .args([
                        "build",
                        "--locked",
                        "--profile",
                        cargo_profile,
                        "--bin",
                        "agentic-navigation-guide",
                    ])
                    .current_dir(env!("CARGO_MANIFEST_DIR"))
                    .env("CARGO_TARGET_DIR", target_dir)
                    .output()
                    .expect("build CLI for binary-owned subprocess tests");
                assert!(
                    output.status.success(),
                    "building the CLI for binary-owned tests failed:\nstdout:\n{}\nstderr:\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }

            assert!(
                binary.is_file(),
                "Cargo-built CLI is unavailable at {}",
                binary.display()
            );
            binary
        })
        .as_path()
}

/// The Cargo profile directory (for example `target/debug`) that holds the
/// test executable's final artifacts.
///
/// Cargo before 1.100 places unit-test executables at
/// `<target>/<profile>/deps/<exe>`; Cargo 1.100's build-directory layout
/// places them at `<target>/<profile>/build/<package>/<hash>/out/<exe>`. The
/// profile directory is the parent of the nearest `deps` or `build`
/// ancestor, or the executable's own directory when neither is present.
fn profile_directory_of(test_executable: &Path) -> PathBuf {
    let executable_directory = test_executable
        .parent()
        .expect("test executable has a parent directory");
    executable_directory
        .ancestors()
        .find(|ancestor| {
            ancestor
                .file_name()
                .is_some_and(|name| name == "deps" || name == "build")
        })
        .and_then(Path::parent)
        .unwrap_or(executable_directory)
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::profile_directory_of;
    use std::path::Path;

    #[test]
    fn profile_directory_handles_legacy_and_build_dir_layouts() {
        for (executable, profile) in [
            ("/t/debug/deps/agentic_navigation_guide-0a1b", "/t/debug"),
            (
                "/t/debug/build/agentic-navigation-guide/7bca3ba4/out/agentic_navigation_guide-7bca3ba4",
                "/t/debug",
            ),
            ("/t/release/deps/agentic_navigation_guide-0a1b", "/t/release"),
            ("/t/debug/agentic_navigation_guide-0a1b", "/t/debug"),
        ] {
            assert_eq!(
                profile_directory_of(Path::new(executable)),
                Path::new(profile),
                "{executable}"
            );
        }
    }
}
