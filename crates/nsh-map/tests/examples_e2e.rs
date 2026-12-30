//! Headless NSH E2E test verifying the example application under `examples/interactive-map/`.

#![cfg(not(target_arch = "wasm32"))]

use std::path::{Path, PathBuf};

use nsh_testing::{TestRun, TestStatus, compiler, run_file};

fn example_src_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name)
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap_or_else(|err| panic!("create '{}': {err}", dst.display()));
    let entries = std::fs::read_dir(src).unwrap_or_else(|err| panic!("read '{}': {err}", src.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|err| panic!("read entry in '{}': {err}", src.display()));
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let file_type = entry
            .file_type()
            .unwrap_or_else(|err| panic!("stat '{}': {err}", src_path.display()));
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path);
        } else if file_type.is_file() {
            std::fs::copy(&src_path, &dst_path).unwrap_or_else(|err| {
                panic!("copy '{}' -> '{}': {err}", src_path.display(), dst_path.display())
            });
        }
    }
}

fn run_staged_example(staged_dir: &Path, work_dir: PathBuf) {
    let ui_sets = vec![nsh_map::registry()];
    let run = TestRun {
        ui_sets: ui_sets.clone(),
        compile: compiler(ui_sets),
        work_dir,
        filters: Vec::new(),
        only_tests: None,
        bail: None,
        retry: 0,
        trace: None,
        host: None,
        target: None,
        page_host: None,
    };
    let results = run_file(&run, &staged_dir.join("App.test.tsx"), &mut |_| {})
        .unwrap_or_else(|err| panic!("run example test in '{}': {err:?}", staged_dir.display()));
    assert!(!results.is_empty(), "expected at least one test in '{}'", staged_dir.display());
    let failures: Vec<_> = results
        .iter()
        .filter(|r| r.status != TestStatus::Passed || r.failure.is_some())
        .collect();
    assert!(
        failures.is_empty(),
        "example '{}' test(s) failed:\n{failures:#?}",
        staged_dir.display()
    );
}

#[test]
fn example_interactive_map_runs_headless_end_to_end() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let app_dir = tmp.path().join("interactive-map");
    let work_dir = tmp.path().join("work");
    copy_dir_recursive(&example_src_dir("interactive-map"), &app_dir);

    run_staged_example(&app_dir, work_dir);
}
