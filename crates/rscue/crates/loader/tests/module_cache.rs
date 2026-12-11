//! `CueCacheLayout::ensure_extracted`: Go `cue` `modcache.Fetch` parity (lock, `.partial`,
//! `.mod` / `.zip` reuse, read-only extracted directories).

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

    assert!(std::fs::metadata(&dir).unwrap().permissions().readonly());
    assert!(std::fs::write(dir.join("new.cue"), "x: 1\n").is_err());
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
