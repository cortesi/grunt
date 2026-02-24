//! Cache policy and operations tests.

mod common;

use std::fs;

use tempfile::tempdir;

use grunt::forge::cache::ArtifactCache;
use grunt::{Diagnostic, Grunt};

#[test]
fn lru_eviction_prefers_oldest_access() {
    let root = tempdir().expect("tempdir");
    let cache = ArtifactCache::new(root.path(), 20, None).expect("cache");

    let key_a = [1_u8; 32];
    let key_b = [2_u8; 32];
    let key_c = [3_u8; 32];

    cache
        .store(key_a, [9_u8; 32], b"aaaaaaaaaa", &Vec::<Diagnostic>::new())
        .expect("store a");
    cache
        .store(key_b, [9_u8; 32], b"bbbbbbbbbb", &Vec::<Diagnostic>::new())
        .expect("store b");

    let _ = cache.lookup(key_a).expect("touch a");

    cache
        .store(key_c, [9_u8; 32], b"cccccccccc", &Vec::<Diagnostic>::new())
        .expect("store c");

    assert!(cache.lookup(key_c).expect("lookup c").is_some());

    let present = [key_a, key_b, key_c]
        .into_iter()
        .filter(|key| cache.lookup(*key).expect("lookup").is_some())
        .count();
    assert_eq!(present, 2);
}

#[tokio::test]
async fn wasmtime_cache_directory_populates_across_instances() {
    let root = tempdir().expect("tempdir");
    let root_path = root.path().to_path_buf();
    let source = common::script(
        r#"
#[grunt_guest::main]
fn execute(req: u32) -> Result<u32, String> {
    Ok(req + 1)
}
"#,
    );

    let grunt_a = Grunt::new(common::test_config(root_path.clone()))
        .await
        .expect("new grunt a");
    let compiled_a = grunt_a.prepare(source.clone()).await.expect("prepare a");
    let prepared_a = compiled_a.bind::<u32, u32>();
    let value = prepared_a.execute(1, ()).await.expect("execute a");
    assert_eq!(value, 2);
    drop(prepared_a);
    drop(compiled_a);
    drop(grunt_a);

    let wasmtime_cache_dir = root_path.join("cache/wasmtime");
    let first_count = count_files(&wasmtime_cache_dir);
    assert!(
        first_count > 0,
        "expected cache files in {wasmtime_cache_dir:?}"
    );

    let grunt_b = Grunt::new(common::test_config(root_path.clone()))
        .await
        .expect("new grunt b");
    let compiled_b = grunt_b.prepare(source).await.expect("prepare b");
    let prepared_b = compiled_b.bind::<u32, u32>();
    let value = prepared_b.execute(2, ()).await.expect("execute b");
    assert_eq!(value, 3);
    drop(grunt_b);

    let second_count = count_files(&wasmtime_cache_dir);
    assert!(second_count > 0);
}

fn count_files(root: &std::path::Path) -> usize {
    if !root.exists() {
        return 0;
    }

    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                count += 1;
            }
        }
    }
    count
}
