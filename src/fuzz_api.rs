//! Fuzz surface: one function per `cargo fuzz` target (`fuzz/fuzz_targets/`), each taking
//! arbitrary bytes and checking the invariants of the matching parser.
//!
//! Built only in tests and fuzzing (`cfg(any(test, fuzzing))`): the published binary does not
//! carry this module. The unit tests below run the same functions over the seeds in
//! `fuzz/seeds/`, so every failure the fuzzer finds becomes a regression test in `cargo test`.
//!
//! Local run (regular terminal, no elevation):
//!
//! ```text
//! cargo +nightly fuzz run compact_output fuzz/corpus/compact_output fuzz/seeds/compact_output
//! ```

use std::path::{Path, PathBuf};

use crate::config::{
    Algorithm, AppConfig, DriveConfig, FolderRule, normalize_drive_letter, normalize_path_key,
    path_is_within,
};
use crate::discovery::{CompactMode, MemFs, PlanRequest, plan_run_with_fs};
use crate::parser::{FolderParseAccumulator, ParsedLine, parse_localized_u64};
use crate::report::printable;
use crate::update::{parse_release_json, parse_version, read_package};

/// Panic hook of the targets (`fuzz_target!(init: ...)`): on Windows the `std::process::abort`
/// of the default `libfuzzer-sys` hook exits through `__fastfail` (`STATUS_STACK_BUFFER_OVERRUN`),
/// which libFuzzer does not intercept, so the failing input is lost. The CRT `abort()` raises
/// `SIGABRT`, which libFuzzer handles by saving the input to `fuzz/artifacts/<target>/`.
#[cfg_attr(
    windows,
    expect(unsafe_code, reason = "CRT abort() so libFuzzer saves the input")
)]
#[expect(
    clippy::disallowed_methods,
    reason = "crash hook of the fuzz targets (not in the published binary)"
)]
pub fn install_crash_hook() {
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn abort() -> !;
        }
        std::panic::set_hook(Box::new(|info| {
            eprintln!("{info}");
            // SAFETY: the CRT `abort` takes no arguments and never returns; it only raises `SIGABRT`
            // and ends the process.
            unsafe { abort() }
        }));
    }
}

/// `compact.exe` output (child process text, en-US/pt-BR), line by line.
pub fn compact_output(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let mut acc = FolderParseAccumulator::default();
    for line in text.lines() {
        match acc.ingest(line) {
            ParsedLine::FileCompressed { name, .. } => assert!(!name.is_empty()),
            ParsedLine::SummaryRatio(r) => assert!(r.is_finite() && r >= 0.0, "taxa {r}"),
            _ => {}
        }
        let shown = printable(line);
        assert!(!shown.chars().any(char::is_control));
        // File-list mode (file cache): each `compact.exe` call ends with its own summary, and
        // closing the call must not change what the folder reports.
        if line.trim_start().starts_with("The compression ratio") {
            let totals = |a: &FolderParseAccumulator| {
                (
                    a.effective_files(),
                    a.effective_original_bytes(),
                    a.effective_compressed_bytes(),
                )
            };
            let before = totals(&acc);
            acc.finish_batch();
            assert_eq!(
                before,
                totals(&acc),
                "finish_batch changed the folder totals"
            );
        }
    }
    let ratio = acc.effective_ratio();
    assert!(ratio.is_finite() && ratio >= 0.0, "taxa efetiva {ratio}");
    assert!(acc.effective_saved_bytes() <= acc.effective_original_bytes());
}

/// Numbers with thousands separators (`104.004`, `1,048,576`, NBSP).
pub fn localized_number(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    if let Some(n) = parse_localized_u64(&text) {
        // Only digits count: the value is exactly the number they form.
        let digits: String = text.chars().filter(char::is_ascii_digit).collect();
        assert_eq!(digits.parse::<u64>().ok(), Some(n), "entrada {text:?}");
    }
    // Round trip: any u64 formatted with pt-BR separators reads back unchanged.
    if data.len() >= 8 {
        let n = u64::from_le_bytes(data[..8].try_into().unwrap_or_default());
        assert_eq!(parse_localized_u64(&group_thousands(n)), Some(n));
    }
}

fn group_thousands(n: u64) -> String {
    let raw = n.to_string();
    let mut out = String::with_capacity(raw.len() + raw.len() / 3);
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

/// JSON response of the GitHub releases API (auto-updater).
pub fn release_json(data: &[u8]) {
    let Ok(json) = std::str::from_utf8(data) else {
        return;
    };
    for current in ["0.0.0", "0.1.1"] {
        if let Ok(Some(rel)) = parse_release_json(json, current) {
            assert!(rel.zip_url.starts_with("https://"));
            assert_eq!(rel.sha256.len(), 64);
            assert!(
                rel.sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert!(parse_version(&rel.version) > parse_version(current));
        }
    }
    if let Some((a, b, c)) = parse_version(json) {
        assert_eq!(parse_version(&format!("{a}.{b}.{c}")), Some((a, b, c)));
    }
}

/// Release ZIP package (what the auto-updater extracts from it).
pub fn update_zip(data: &[u8]) {
    if let Ok(package) = read_package(data) {
        assert!(package.exe.starts_with(b"MZ"));
        for (rel, _) in &package.terminal {
            assert!(!rel.starts_with('/') && !rel.contains([':', '\\']));
            assert!(rel.split('/').all(|part| !part.is_empty() && part != ".."));
        }
    }
}

/// `compact-runner.toml` (edited by hand by the user).
pub fn config_toml(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    if let Ok(letter) = normalize_drive_letter(&text) {
        assert!(letter.is_ascii_uppercase());
    }
    let Ok(cfg) = toml::from_str::<AppConfig>(&text) else {
        return;
    };
    if cfg.validate().is_ok() {
        for drive in &cfg.drives {
            assert!(drive.normalized_letter().is_ok());
        }
    }
    for probe in [r"C:\", r"C:\Apps", r"d:/Jogos/", r"\\?\E:\x", "", r"Z:"] {
        let _ = cfg.algorithm_for_path(Path::new(probe));
    }
}

/// `[[folders]]` rules and exclusions, one per line (paths relative to `C:\`).
pub fn path_rules(data: &[u8]) {
    const ALGS: [Algorithm; 4] = [
        Algorithm::Xpress4k,
        Algorithm::Xpress8k,
        Algorithm::Xpress16k,
        Algorithm::Lzx,
    ];
    let text = String::from_utf8_lossy(data);
    let lines: Vec<&str> = text.lines().take(16).collect();

    for line in &lines {
        let key = normalize_path_key(line);
        assert!(key.is_empty() || path_is_within(&key, &key));
        assert!(!key.ends_with('\\'));
    }

    // Every rule applies to the folder itself and to a synthetic child (`#` never appears in the
    // rules, so no more specific rule can cover that child). The `#` is stripped before the
    // `trim`: `C:\x ` is the folder `C:\x` (Windows drops a trailing space in a path), whose
    // child is `C:\x\#filho`, not `C:\x \#filho`.
    let folders = lines
        .iter()
        .zip(ALGS.iter().cycle())
        .map(|(line, alg)| FolderRule {
            path: PathBuf::from(format!(r"C:\{}", line.replace('#', "").trim())),
            algorithm: *alg,
        })
        .collect();
    let cfg = AppConfig {
        folders,
        ..AppConfig::default()
    };
    if cfg.validate().is_ok() {
        for rule in &cfg.folders {
            assert_eq!(cfg.algorithm_for_path(&rule.path), rule.algorithm);
            assert_eq!(
                cfg.algorithm_for_path(&rule.path.join("#filho")),
                rule.algorithm,
                "{}",
                rule.path.display()
            );
        }
    }

    // Runs the real planner in memory (All + UncompactExcluded) over the folders and exclusions.
    let mut mem = MemFs::default();
    let root = Path::new(r"C:\");
    mem.add_dir(root);
    for line in &lines {
        let key = normalize_path_key(line);
        let rel = key
            .strip_prefix(r"c:\")
            .unwrap_or(&key)
            .trim_start_matches('\\');
        if rel.is_empty() || rel.contains(':') {
            continue;
        }
        let dir = root.join(rel);
        mem.add_dir(&dir);
        mem.add_dir(&dir.join("child"));
    }

    let excludes: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    let drive_cfg = AppConfig {
        global_excludes: Vec::new(),
        drives: vec![DriveConfig {
            letter: "C".to_owned(),
            algorithm: Algorithm::Xpress4k,
            excludes,
        }],
        folders: cfg.folders,
        ..AppConfig::default()
    };

    if let Ok(plans) = plan_run_with_fs(
        PlanRequest::All {
            filter_drives: None,
            force: false,
        },
        &drive_cfg,
        &mem,
    ) && let Some(plan) = plans.first()
    {
        for task in &plan.tasks {
            assert!(!task.name.is_empty());
            assert!(matches!(task.mode, CompactMode::StandardExe(_)));
        }
        for pair in plan.tasks.windows(2) {
            assert!(
                pair[0].name.to_ascii_lowercase() <= pair[1].name.to_ascii_lowercase(),
                "tasks fora de ordem: {:?} > {:?}",
                pair[0].name,
                pair[1].name
            );
        }
    }

    if let Ok(plans) = plan_run_with_fs(
        PlanRequest::UncompactExcluded {
            filter_drives: None,
        },
        &drive_cfg,
        &mem,
    ) {
        for plan in &plans {
            for task in &plan.tasks {
                let key = normalize_path_key(&task.path.to_string_lossy());
                assert!(key.starts_with(r"c:\"), "path escaped the root: {key:?}");
                // Windows resolves `C:\.`, `C:\...` and `C:\Foo\..` to the root.
                assert!(
                    key.split('\\')
                        .all(|part| part.is_empty() || !part.trim_end_matches('.').is_empty()),
                    "path with a dot component: {key:?}"
                );
            }
        }
    }
}

/// Sanitizing external text before it reaches the TUI.
pub fn printable_text(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    let shown = printable(&text);
    assert!(!shown.chars().any(char::is_control));
    assert_eq!(shown.chars().count(), text.chars().count());
    if !text.chars().any(char::is_control) {
        assert!(matches!(shown, std::borrow::Cow::Borrowed(_)));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// Runs every seed in `fuzz/seeds/<target>/` through the target (regression for fuzz failures).
    fn run_seeds(target: &str, f: fn(&[u8])) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fuzz")
            .join("seeds")
            .join(target);
        let mut count = 0;
        for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = entry.unwrap().path();
            f(&std::fs::read(&path).unwrap());
            count += 1;
        }
        assert!(count > 0, "no seeds in {}", dir.display());
    }

    #[test]
    fn fuzz_seeds_compact_output() {
        run_seeds("compact_output", compact_output);
    }

    #[test]
    fn fuzz_seeds_localized_number() {
        run_seeds("localized_number", localized_number);
    }

    #[test]
    fn fuzz_seeds_release_json() {
        run_seeds("release_json", release_json);
    }

    #[test]
    fn fuzz_seeds_update_zip() {
        run_seeds("update_zip", update_zip);
    }

    #[test]
    fn fuzz_seeds_config_toml() {
        run_seeds("config_toml", config_toml);
    }

    #[test]
    fn fuzz_seeds_path_rules() {
        run_seeds("path_rules", path_rules);
    }

    #[test]
    fn fuzz_seeds_printable_text() {
        run_seeds("printable_text", printable_text);
    }

    #[test]
    fn group_thousands_matches_pt_br_format() {
        assert_eq!(group_thousands(0), "0");
        assert_eq!(group_thousands(999), "999");
        assert_eq!(group_thousands(104_004), "104.004");
        assert_eq!(group_thousands(1_048_576), "1.048.576");
    }
}
