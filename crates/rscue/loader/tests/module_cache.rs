//! `CueCacheLayout::ensure_extracted`: Go `cue` `modcache.Fetch` parity (lock, `.partial`,
//! `.mod` / `.zip` reuse, read-only extracted directories).
#![expect(
    clippy::unwrap_used,
    reason = "test harness code; clippy's allow-*-in-tests does not reach helper functions"
)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rscue_loader::testing::module_archive;
use rscue_loader::{CueCacheLayout, DownloadedModuleArchive, remove_cache_dir};

const MODULE: &str = "example.com/demo";
const VERSION: &str = "v0.1.0";

struct TempCache {
    root: PathBuf,
    layout: CueCacheLayout,
}

impl TempCache {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rscue-cache-{name}-{}", std::process::id()));
        let _ = remove_cache_dir(&root);
        Self {
            layout: CueCacheLayout::from_cue_cache_dir(&root),
            root,
        }
    }

    fn download_file(&self, suffix: &str) -> PathBuf {
        self.layout.download_file(MODULE, VERSION, suffix).unwrap()
    }
}

impl Drop for TempCache {
    fn drop(&mut self) {
        let _ = remove_cache_dir(&self.root);
    }
}

fn archive() -> DownloadedModuleArchive {
    module_archive(&[
        (
            "cue.mod/module.cue",
            "module: \"example.com/demo@v0\"\nlanguage: version: \"v0.18.0\"\n",
        ),
        ("demo.cue", "package demo\nx: 42\n"),
    ])
}

#[test]
fn concurrent_extractions_download_once() {
    let cache = TempCache::new("concurrent");
    let downloads = AtomicUsize::new(0);

    let dirs: Vec<PathBuf> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    cache
                        .layout
                        .ensure_extracted(MODULE, VERSION, || {
                            downloads.fetch_add(1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(50));
                            Ok(archive())
                        })
                        .unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    assert_eq!(downloads.load(Ordering::SeqCst), 1);
    assert!(dirs.iter().all(|d| d == &dirs[0]));
    assert_eq!(
        std::fs::read_to_string(dirs[0].join("demo.cue")).unwrap(),
        "package demo\nx: 42\n"
    );
    assert!(!cache.download_file("partial").exists());
    assert_eq!(
        std::fs::read(cache.download_file("zip")).unwrap(),
        archive().zip_bytes
    );
    assert_eq!(
        std::fs::read(cache.download_file("mod")).unwrap(),
        archive().module_file_bytes
    );
}

#[test]
fn stale_partial_extraction_is_replaced() {
    let cache = TempCache::new("stale");
    let dir = cache.layout.extract_dir(MODULE, VERSION).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("leftover.cue"), "package demo\n").unwrap();
    // A crashed extraction leaves read-only files and directories behind.
    for path in [dir.join("leftover.cue"), dir.clone()] {
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    std::fs::create_dir_all(cache.download_file("partial").parent().unwrap()).unwrap();
    std::fs::write(cache.download_file("partial"), b"").unwrap();

    let got = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();

    assert_eq!(got, dir);
    assert!(!dir.join("leftover.cue").exists());
    assert!(dir.join("demo.cue").is_file());
    assert!(!cache.download_file("partial").exists());
}

#[test]
fn cached_zip_and_mod_are_reused_without_downloading() {
    let cache = TempCache::new("reuse");
    let dir = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();
    remove_cache_dir(&dir).unwrap();

    let again = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || panic!("must not download"))
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(again.join("demo.cue")).unwrap(),
        "package demo\nx: 42\n"
    );
}

#[test]
fn extracted_directories_are_read_only() {
    let cache = TempCache::new("readonly");
    let dir = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();

    for sub in [dir.clone(), dir.join("cue.mod")] {
        assert!(std::fs::metadata(&sub).unwrap().permissions().readonly());
    }
    // Directory mode bits only block file creation on Unix, and not for root.
    #[cfg(unix)]
    if !running_as_root(&cache.root) {
        assert!(std::fs::write(dir.join("new.cue"), "x: 1\n").is_err());
    }
}

/// Whether files we create are owned by uid 0 (no libc needed).
#[cfg(unix)]
fn running_as_root(scratch: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let probe = scratch.join("uid-probe");
    std::fs::write(&probe, b"").unwrap();
    let uid = std::fs::metadata(&probe).unwrap().uid();
    std::fs::remove_file(&probe).unwrap();
    uid == 0
}

#[test]
fn corrupt_archive_is_not_cached() {
    let cache = TempCache::new("corrupt");
    let corrupt = DownloadedModuleArchive {
        zip_bytes: b"not a zip".to_vec(),
        ..archive()
    };

    assert!(
        cache
            .layout
            .ensure_extracted(MODULE, VERSION, || Ok(corrupt))
            .is_err()
    );
    assert!(!cache.download_file("zip").exists());

    let dir = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();
    assert!(dir.join("demo.cue").is_file());
}

#[test]
fn cached_zip_without_mod_is_reused_like_go_cue() {
    let cache = TempCache::new("zip-only");
    let dir = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();
    remove_cache_dir(&dir).unwrap();
    std::fs::remove_file(cache.download_file("mod")).unwrap();

    let again = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || panic!("must not download"))
        .unwrap();
    assert!(again.join("demo.cue").is_file());
}

#[test]
fn corrupt_cached_zip_is_downloaded_again() {
    let cache = TempCache::new("corrupt-cached");
    std::fs::create_dir_all(cache.download_file("zip").parent().unwrap()).unwrap();
    std::fs::write(cache.download_file("zip"), b"damaged").unwrap();

    let dir = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();
    assert!(dir.join("demo.cue").is_file());
    assert_eq!(
        std::fs::read(cache.download_file("zip")).unwrap(),
        archive().zip_bytes
    );
}

#[test]
fn leftover_temp_files_are_swept_under_the_lock() {
    let cache = TempCache::new("sweep");
    let at_v = cache.download_file("zip").parent().unwrap().to_path_buf();
    let extract_dir = cache.layout.extract_dir(MODULE, VERSION).unwrap();
    std::fs::create_dir_all(&at_v).unwrap();
    std::fs::create_dir_all(extract_dir.parent().unwrap()).unwrap();
    let leftovers = [
        at_v.join(format!("{VERSION}.zip123456.tmp")),
        at_v.join(format!("{VERSION}.mod.99.tmp")),
        extract_dir.with_file_name(format!("demo@{VERSION}.tmp-42")),
    ];
    for path in &leftovers {
        std::fs::write(path, b"junk").unwrap();
    }
    let unrelated = at_v.join("v9.9.9.zip1.tmp");
    std::fs::write(&unrelated, b"other version").unwrap();

    cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();

    for path in &leftovers {
        assert!(!path.exists(), "{} not swept", path.display());
    }
    assert!(unrelated.exists());
}

#[test]
fn extracted_files_are_read_only() {
    let cache = TempCache::new("readonly-files");
    let dir = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();
    assert!(
        std::fs::metadata(dir.join("demo.cue"))
            .unwrap()
            .permissions()
            .readonly()
    );
}

#[test]
fn regular_file_at_extract_path_is_replaced() {
    let cache = TempCache::new("file-at-dir");
    let dir = cache.layout.extract_dir(MODULE, VERSION).unwrap();
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::write(&dir, b"not a directory").unwrap();

    cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();
    assert!(dir.join("demo.cue").is_file());
}

#[test]
fn waiter_reuses_extraction_finished_while_it_waited_on_the_lock() {
    let cache = TempCache::new("waiter");
    let dir = cache.layout.extract_dir(MODULE, VERSION).unwrap();
    let lock_path = cache.download_file("lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    // Hold the lock from outside, as a concurrent Go `cue` process would.
    let lock = std::fs::File::create(&lock_path).unwrap();
    lock.lock().unwrap();

    std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            cache
                .layout
                .ensure_extracted(MODULE, VERSION, || panic!("must not download"))
        });
        std::thread::sleep(Duration::from_millis(200));
        // The lock holder finishes its own extraction, then releases the lock.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("by-other-process.cue"), "package demo\n").unwrap();
        lock.unlock().unwrap();

        assert_eq!(waiter.join().unwrap().unwrap(), dir);
    });
    assert!(dir.join("by-other-process.cue").is_file());
}

#[test]
fn archives_with_colliding_entries_are_rejected_before_caching() {
    let module_cue = (
        "cue.mod/module.cue",
        "module: \"example.com/demo@v0\"\nlanguage: version: \"v0.18.0\"\n",
    );
    let colliding = [
        [
            module_cue,
            ("demo.cue", "package demo\n"),
            ("Demo.cue", "package demo\n"),
        ],
        [
            module_cue,
            ("demo", "package demo\n"),
            ("demo/x.cue", "package x\n"),
        ],
        // Unclean paths name the same file twice.
        [
            module_cue,
            ("foo.cue", "package demo\n"),
            ("./foo.cue", "package demo\n"),
        ],
        [
            module_cue,
            ("a/b.cue", "package a\n"),
            ("a//b.cue", "package a\n"),
        ],
        // Directory entries take part in collisions, as in Go `modzip`.
        [module_cue, ("Demo/", ""), ("demo/x.cue", "package x\n")],
        [module_cue, ("demo/", ""), ("demo", "package demo\n")],
        // Equal under Unicode case folding (Go `strToFold`), though both already lowercase.
        [
            module_cue,
            ("\u{17F}.cue", "package demo\n"),
            ("s.cue", "package demo\n"),
        ],
        [
            module_cue,
            ("\u{3C2}.cue", "package demo\n"),
            ("\u{3C3}.cue", "package demo\n"),
        ],
    ];
    for (i, files) in colliding.into_iter().enumerate() {
        let cache = TempCache::new(&format!("collision-{i}"));
        let result = cache
            .layout
            .ensure_extracted(MODULE, VERSION, || Ok(module_archive(&files)));
        assert!(result.is_err(), "archive {i} accepted");
        assert!(!cache.download_file("zip").exists(), "archive {i} cached");
    }
}

#[cfg(unix)]
#[test]
fn removing_a_symlinked_extract_dir_leaves_its_target_untouched() {
    use std::os::unix::fs::PermissionsExt;
    let cache = TempCache::new("symlink");
    let outside = cache.root.join("outside.txt");
    std::fs::create_dir_all(&cache.root).unwrap();
    std::fs::write(&outside, b"not cache data").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o400)).unwrap();
    let dir = cache.layout.extract_dir(MODULE, VERSION).unwrap();
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &dir).unwrap();

    cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(archive()))
        .unwrap();

    let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o400);
    assert!(dir.join("demo.cue").is_file());
}

/// An unreadable `.partial` marker must not make a half-extracted directory look complete.
#[cfg(unix)]
#[test]
fn unreadable_partial_marker_is_an_error_not_a_cache_hit() {
    use rscue_core::OsFileSystem;
    use std::os::unix::fs::PermissionsExt;
    let cache = TempCache::new("unreadable-partial");
    if running_as_root(&{
        std::fs::create_dir_all(&cache.root).unwrap();
        cache.root.clone()
    }) {
        return;
    }
    let dir = cache.layout.extract_dir(MODULE, VERSION).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let at_v = cache
        .download_file("partial")
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::create_dir_all(&at_v).unwrap();
    std::fs::write(cache.download_file("partial"), b"").unwrap();
    std::fs::set_permissions(&at_v, std::fs::Permissions::from_mode(0o000)).unwrap();

    let found = cache.layout.find_extracted(&OsFileSystem, MODULE, VERSION);
    let ensured = cache
        .layout
        .ensure_extracted(MODULE, VERSION, || panic!("must not download"));
    std::fs::set_permissions(&at_v, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(found.is_err(), "find_extracted: {found:?}");
    assert!(ensured.is_err(), "ensure_extracted: {ensured:?}");
}

#[test]
fn distinct_names_under_go_case_folding_are_accepted() {
    let cache = TempCache::new("fold-distinct");
    // Go's SimpleFold keeps dotless `ı` distinct from `i`.
    let files = [
        (
            "cue.mod/module.cue",
            "module: \"example.com/demo@v0\"\nlanguage: version: \"v0.18.0\"\n",
        ),
        ("\u{131}.cue", "package demo\n"),
        ("i.cue", "package demo\n"),
        ("sub/", ""),
        ("sub/x.cue", "package sub\n"),
    ];
    cache
        .layout
        .ensure_extracted(MODULE, VERSION, || Ok(module_archive(&files)))
        .unwrap();
}
