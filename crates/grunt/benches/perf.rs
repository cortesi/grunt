//! Manual performance benchmarks for Grunt hot and cold paths.
#![allow(missing_docs)]

use criterion::{Criterion, criterion_group, criterion_main};
use grunt::{Grunt, GruntConfig, TemplateSpec, WasiPolicy};
use tempfile::tempdir;

fn bench_cold_build(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    c.bench_function("cold_build_prepare", |b| {
        b.iter(|| {
            let root = tempdir().expect("tempdir");
            let mut config: GruntConfig<()> = GruntConfig::new(
                root.path().to_path_buf(),
                TemplateSpec::default(),
                Box::new(()),
            );
            config.skip_warmup = true;
            config.wasi_policy = WasiPolicy::deny_all();
            let grunt = rt.block_on(Grunt::new(config)).expect("new grunt");
            let source = script(1);
            let _ = rt.block_on(grunt.prepare(source)).expect("prepare");
        });
    });
}

fn bench_warm_build(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let root = tempdir().expect("tempdir");
    let mut config: GruntConfig<()> = GruntConfig::new(
        root.path().to_path_buf(),
        TemplateSpec::default(),
        Box::new(()),
    );
    config.skip_warmup = true;
    config.wasi_policy = WasiPolicy::deny_all();
    let grunt = rt.block_on(Grunt::new(config)).expect("new grunt");
    let _ = rt.block_on(grunt.prepare(script(1))).expect("prepare base");

    c.bench_function("warm_build_prepare", |b| {
        let mut idx = 2_u32;
        b.iter(|| {
            idx = idx.saturating_add(1);
            let _ = rt.block_on(grunt.prepare(script(idx))).expect("prepare");
        });
    });
}

fn bench_cache_hit(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let root = tempdir().expect("tempdir");
    let mut config: GruntConfig<()> = GruntConfig::new(
        root.path().to_path_buf(),
        TemplateSpec::default(),
        Box::new(()),
    );
    config.skip_warmup = true;
    config.wasi_policy = WasiPolicy::deny_all();
    let grunt = rt.block_on(Grunt::new(config)).expect("new grunt");
    let source = script(7);
    let _ = rt
        .block_on(grunt.prepare(source.clone()))
        .expect("prepare first");

    c.bench_function("cache_hit_prepare", |b| {
        b.iter(|| {
            let _ = rt
                .block_on(grunt.prepare(source.clone()))
                .expect("prepare hit");
        });
    });
}

fn bench_execution(c: &mut Criterion) {
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let root = tempdir().expect("tempdir");
    let mut config: GruntConfig<()> = GruntConfig::new(
        root.path().to_path_buf(),
        TemplateSpec::default(),
        Box::new(()),
    );
    config.skip_warmup = true;
    config.wasi_policy = WasiPolicy::deny_all();
    let grunt = rt.block_on(Grunt::new(config)).expect("new grunt");
    let source = script(9);
    let compiled = rt.block_on(grunt.prepare(source)).expect("prepare");
    let prepared = compiled.bind::<u32, u32>();

    c.bench_function("execute_noop", |b| {
        b.iter(|| {
            let _ = rt.block_on(prepared.execute(5, ())).expect("execute");
        });
    });
}

fn script(multiplier: u32) -> String {
    format!(
        r#"use prelude::*;

#[grunt_guest::main]
fn execute(req: u32) -> Result<u32, String> {{
    Ok(req * {multiplier})
}}
"#
    )
}

criterion_group!(
    benches,
    bench_cold_build,
    bench_warm_build,
    bench_cache_hit,
    bench_execution
);
criterion_main!(benches);
