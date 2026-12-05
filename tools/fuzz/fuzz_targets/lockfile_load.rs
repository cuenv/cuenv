//! `cuenv.lock` is committed to the repository, so anyone who can open a
//! pull request controls its bytes. Loading must refuse or accept it, never
//! panic, and what it accepts must save and load back unchanged.

#![no_main]

use cuenv_manifest::lockfile::Lockfile;
use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;

fn scratch_path() -> PathBuf {
    std::env::temp_dir().join(format!("cuenv-fuzz-lockfile-{}.lock", std::process::id()))
}

fuzz_target!(|data: &[u8]| {
    let path = scratch_path();
    if std::fs::write(&path, data).is_err() {
        return;
    }
    if let Ok(Some(lockfile)) = Lockfile::load(&path) {
        let Ok(()) = lockfile.save(&path) else {
            panic!("a lockfile that loaded does not save: {lockfile:?}");
        };
        let Ok(Some(again)) = Lockfile::load(&path) else {
            panic!("a lockfile that was saved does not load: {lockfile:?}");
        };
        assert_eq!(again, lockfile, "save then load changed the lockfile");
    }
});
