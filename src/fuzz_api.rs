//! Superfície de fuzz: uma função por alvo do `cargo fuzz` (`fuzz/fuzz_targets/`), cada uma
//! recebendo bytes arbitrários e conferindo as invariantes do parser correspondente.
//!
//! Compilado só em testes e no fuzz (`cfg(any(test, fuzzing))`): o binário publicado não carrega
//! este módulo. Os testes de unidade abaixo passam pelas mesmas funções com as sementes de
//! `fuzz/seeds/`, então cada falha encontrada pelo fuzz vira regressão no `cargo test`.
//!
//! Rodada local (terminal comum, sem elevação):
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
use crate::update::{extract_exe_from_zip, parse_release_json, parse_version};

/// Hook de panic dos alvos (`fuzz_target!(init: ...)`): no Windows o `std::process::abort` do
/// hook padrão do `libfuzzer-sys` encerra via `__fastfail` (`STATUS_STACK_BUFFER_OVERRUN`), que
/// o libFuzzer não intercepta, e a entrada que falhou se perde. O `abort()` da CRT levanta
/// `SIGABRT`, que o libFuzzer trata gravando a entrada em `fuzz/artifacts/<alvo>/`.
#[cfg_attr(
    windows,
    expect(
        unsafe_code,
        reason = "abort() da CRT para o libFuzzer gravar a entrada"
    )
)]
#[expect(
    clippy::disallowed_methods,
    reason = "hook de crash dos alvos de fuzz (fora do binário publicado)"
)]
pub fn install_crash_hook() {
    #[cfg(windows)]
    {
        unsafe extern "C" {
            fn abort() -> !;
        }
        std::panic::set_hook(Box::new(|info| {
            eprintln!("{info}");
            // SAFETY: `abort` da CRT não recebe argumentos nem retorna; só levanta `SIGABRT`
            // e encerra o processo.
            unsafe { abort() }
        }));
    }
}

/// Saída do `compact.exe` (texto de processo filho, en-US/pt-BR), linha a linha.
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
    }
    let ratio = acc.effective_ratio();
    assert!(ratio.is_finite() && ratio >= 0.0, "taxa efetiva {ratio}");
    assert!(acc.effective_saved_bytes() <= acc.effective_original_bytes());
}

/// Números com separadores de milhar (`104.004`, `1,048,576`, NBSP).
pub fn localized_number(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    if let Some(n) = parse_localized_u64(&text) {
        // Só dígitos contam: o valor é exatamente o número formado por eles.
        let digits: String = text.chars().filter(char::is_ascii_digit).collect();
        assert_eq!(digits.parse::<u64>().ok(), Some(n), "entrada {text:?}");
    }
    // Ida e volta: qualquer u64 formatado com separadores pt-BR é lido de volta igual.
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

/// Resposta JSON da API de releases do GitHub (auto-updater).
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

/// Pacote ZIP da release (extração do executável no auto-updater).
pub fn update_zip(data: &[u8]) {
    if let Ok(exe) = extract_exe_from_zip(data) {
        assert!(exe.starts_with(b"MZ"));
    }
}

/// `compact-runner.toml` (editado à mão pelo usuário).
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
    for probe in [r"C:\", r"C:\Programs", r"d:/Jogos/", r"\\?\E:\x", "", r"Z:"] {
        let _ = cfg.algorithm_for_path(Path::new(probe));
    }
}

/// Regras `[[folders]]` e exclusões, uma por linha (caminhos relativos a `C:\`).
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

    // Toda regra vale para a própria pasta e para um filho sintético (`#` não aparece nas
    // regras, então nenhuma regra mais específica pode cobrir esse filho). O `#` sai antes do
    // `trim`: `C:\x ` é a pasta `C:\x` (o Windows descarta espaço no fim do caminho), cujo filho
    // é `C:\x\#filho`, não `C:\x \#filho`.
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

    // Testa o planejador real em memória (All + UncompactExcluded) sobre as pastas e exclusões.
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
                assert!(key.starts_with(r"c:\"), "caminho escapou da raiz: {key:?}");
            }
        }
    }
}

/// Sanitização de texto externo antes de ir para a TUI.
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

    /// Passa cada semente de `fuzz/seeds/<alvo>/` pelo alvo (regressão das falhas do fuzz).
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
        assert!(count > 0, "sem sementes em {}", dir.display());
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
