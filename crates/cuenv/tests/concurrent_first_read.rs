//! Several cuenv processes starting together on a project whose generated
//! `scripts.gen.cue` does not exist yet.
//!
//! One of them writes the file. Each of the others evaluated the project
//! before it appeared and, finding it there at sync time, had nothing left to
//! write; it must evaluate again rather than go on with a value computed
//! without the scripts. The project lives in a copy, with its own home.

use std::error::Error;
use std::path::Path;
use std::process::{Command, Stdio};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const READERS: usize = 4;
const BATCHES: usize = 3;

fn copy_directory(src: &Path, dst: &Path) -> TestResult {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_directory(&entry.path(), &target)?;
        } else if entry.file_type()?.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[test]
fn concurrent_first_readers_all_see_the_scripts() -> TestResult {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or("the repository root")?;
    let scratch = tempfile::tempdir()?;
    let project = scratch.path().join("repo");
    for directory in ["cue.mod", "schema", "examples/scripts"] {
        copy_directory(&repository.join(directory), &project.join(directory))?;
    }
    let generated = project.join("examples/scripts/scripts.gen.cue");
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home)?;

    for batch in 0..BATCHES {
        let _ = std::fs::remove_file(&generated);
        let readers: Vec<_> = (0..READERS)
            .map(|_| {
                Command::new(env!("CARGO_BIN_EXE_cuenv"))
                    .env_clear()
                    .env("PATH", std::env::var("PATH").unwrap_or_default())
                    .env("HOME", &home)
                    .env("CUENV_CACHE_DIR", home.join("cache"))
                    .args(["task", "--package", "examples", "--path"])
                    .arg(project.join("examples/scripts"))
                    .args(["--output", "json"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
            })
            .collect::<Result<_, _>>()?;
        for reader in readers {
            let output = reader.wait_with_output()?;
            assert!(
                output.status.success(),
                "batch {batch}: a reader failed\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert!(
            generated.is_file(),
            "batch {batch}: scripts.gen.cue was written"
        );
    }
    Ok(())
}
