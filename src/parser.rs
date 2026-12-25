/// Parsed structured events from `compact.exe` output lines.
#[derive(Debug, Clone, PartialEq)]
pub enum ParsedLine {
    /// Entering a directory: `Compressing files in C:\Foo\Bar\`
    EnteringDir(String),
    /// A file was compressed: `a.txt 65002 : 8192 = 7,9 to 1 [OK]`
    FileCompressed {
        name: String,
        original_bytes: u64,
        compressed_bytes: u64,
    },
    /// A file was uncompressed: `a.txt [OK]`
    FileUncompressed(String),
    /// A file failed to compress: `foo.dll ... [ERR]`
    FileError(String),
    /// Summary line 1: `2 files within 2 directories were compressed.`
    SummaryFiles { files: u64, directories: u64 },
    /// Summary line 2: `104.004 total bytes of data are stored in 12.288 bytes.`
    SummaryBytes {
        original_bytes: u64,
        compressed_bytes: u64,
    },
    /// Summary line 3: `The compression ratio is 8,5 to 1.`
    SummaryRatio(f64),
    /// Unrecognized or informational line.
    Other,
}

/// Parses a single line emitted by `compact.exe` (locale-resilient for pt-BR & en-US formatting).
pub fn parse_compact_line(raw: &str) -> ParsedLine {
    let line = raw.trim();
    if line.is_empty() {
        return ParsedLine::Other;
    }

    // 1. Entering directory (EN-US / PT-BR, compress & uncompress)
    if let Some(dir) = line
        .strip_prefix("Compressing files in ")
        .or_else(|| line.strip_prefix("Uncompressing files in "))
        .or_else(|| line.strip_prefix("Compactando arquivos em "))
        .or_else(|| line.strip_prefix("Descompactando arquivos em "))
    {
        return ParsedLine::EnteringDir(dir.trim().to_owned());
    }

    // 2. File compressed or uncompressed line ending with `[OK]`
    if let Some(before_ok) = line.strip_suffix("[OK]") {
        let prefix = before_ok.trim();
        if let Some(parsed) = parse_file_ok_line(prefix) {
            return parsed;
        }
        if !prefix.is_empty() {
            return ParsedLine::FileUncompressed(prefix.to_owned());
        }
    }

    // 3. File error line: `<name> ... [ERR]`
    if let Some(before_err) = line.strip_suffix("[ERR]") {
        let name = before_err
            .split_whitespace()
            .next()
            .unwrap_or(before_err.trim())
            .to_owned();
        return ParsedLine::FileError(name);
    }

    // 4. Summary line 1: `<N> files within <M> directories were compressed.`
    if let Some((files, dirs)) = parse_summary_files_line(line) {
        return ParsedLine::SummaryFiles {
            files,
            directories: dirs,
        };
    }

    // 5. Summary line 2: `<ORIG> total bytes of data are stored in <COMP> bytes.`
    if let Some((orig, comp)) = parse_summary_bytes_line(line) {
        return ParsedLine::SummaryBytes {
            original_bytes: orig,
            compressed_bytes: comp,
        };
    }

    // 6. Summary line 3: `The compression ratio is <R> to 1.`
    if let Some(ratio) = parse_summary_ratio_line(line) {
        return ParsedLine::SummaryRatio(ratio);
    }

    ParsedLine::Other
}

fn parse_file_ok_line(prefix: &str) -> Option<ParsedLine> {
    let (sizes_part, _ratio_part) = prefix.rsplit_once('=')?;
    let (left, right) = sizes_part.rsplit_once(':')?;

    let compressed_bytes = parse_localized_u64(right.trim())?;
    let left_trimmed = left.trim_end();
    let split_idx = left_trimmed.rfind(char::is_whitespace)?;
    let orig_token = &left_trimmed[split_idx..];
    let original_bytes = parse_localized_u64(orig_token.trim())?;
    let name = left_trimmed[..split_idx].trim().to_owned();

    if name.is_empty() {
        return None;
    }

    Some(ParsedLine::FileCompressed {
        name,
        original_bytes,
        compressed_bytes,
    })
}

fn parse_summary_files_line(line: &str) -> Option<(u64, u64)> {
    // EN-US: "2 files within 2 directories were compressed." (also singular "1 file within 1 directory")
    // PT-BR: "2 arquivos em 2 pastas foram compactados."
    let lower = line.to_ascii_lowercase();
    let is_match = (lower.contains("file")
        && lower.contains("within")
        && (lower.contains("compressed") || lower.contains("uncompressed")))
        || (lower.contains("arquivo")
            && (lower.contains("compactado") || lower.contains("descompactado")));

    if !is_match {
        return None;
    }

    let nums: Vec<u64> = line
        .split_whitespace()
        .filter_map(parse_localized_u64)
        .collect();
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

fn parse_summary_bytes_line(line: &str) -> Option<(u64, u64)> {
    // EN-US: "104.004 total bytes of data are stored in 12.288 bytes."
    // PT-BR: "104.004 total de bytes de dados estão armazenados em 12.288 bytes."
    let lower = line.to_ascii_lowercase();
    let matches = (lower.contains("total bytes") && lower.contains("stored in"))
        || (lower.contains("bytes") && lower.contains("armazenad"));

    if !matches {
        return None;
    }

    let nums: Vec<u64> = line
        .split_whitespace()
        .filter_map(parse_localized_u64)
        .collect();
    if nums.len() >= 2 {
        Some((nums[0], nums[1]))
    } else {
        None
    }
}

fn parse_summary_ratio_line(line: &str) -> Option<f64> {
    // EN-US: "The compression ratio is 8,5 to 1."
    // PT-BR: "A taxa de compactação é 8,5 para 1."
    let lower = line.to_ascii_lowercase();
    if !(lower.contains("compression ratio") || lower.contains("taxa de compacta")) {
        return None;
    }

    // Grab the first token containing a digit
    for token in line.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '.' && c != ',');
        if cleaned.chars().any(|c| c.is_ascii_digit()) {
            let normalized = cleaned.replace(',', ".");
            // Finite ratios only: a token with hundreds of digits parses as `inf` in f64.
            if let Ok(val) = normalized.parse::<f64>()
                && val.is_finite()
            {
                return Some(val);
            }
        }
    }
    None
}

/// Parses an integer that may contain locale thousands separators (`.`, `,`, spaces, NBSP).
pub fn parse_localized_u64(token: &str) -> Option<u64> {
    let trimmed = token.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    let mut digits = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if ch == '.' || ch == ',' || ch == '_' || ch == '\u{a0}' {
            continue;
        } else {
            return None;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Splits a line `compact.exe` writes to stderr, `<file name>: <reason>`, into name and reason. The
/// name has no folder. `None` for a line about no file (`Out of memory.`).
pub fn parse_failure_line(line: &str) -> Option<(&str, &str)> {
    // A file name cannot contain `:`, so the first one ends it.
    let (name, reason) = line.trim().split_once(": ")?;
    let (name, reason) = (name.trim(), reason.trim());
    (!name.is_empty() && !reason.is_empty()).then_some((name, reason))
}

/// Totals of the `compact.exe` batches already finished for one folder (file-list mode, used by
/// the file cache: one folder can take several `compact.exe` calls).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BatchTotals {
    pub batches: u64,
    pub files: u64,
    pub original_bytes: u64,
    pub compressed_bytes: u64,
}

/// Accumulates live and final metrics for one folder: a single `compact.exe` invocation, or
/// several when the folder is sent in batches ([`Self::finish_batch`]).
#[derive(Debug, Default, Clone)]
pub struct FolderParseAccumulator {
    pub current_subdir: String,
    pub live_dirs_visited: u64,
    pub live_files_compressed: u64,
    pub live_original_bytes: u64,
    pub live_compressed_bytes: u64,
    pub error_count: u64,
    pub summary_files: Option<u64>,
    pub summary_directories: Option<u64>,
    pub summary_original_bytes: Option<u64>,
    pub summary_compressed_bytes: Option<u64>,
    pub summary_ratio: Option<f64>,
    pub finished_batches: BatchTotals,
}

impl FolderParseAccumulator {
    pub fn ingest(&mut self, line: &str) -> ParsedLine {
        let parsed = parse_compact_line(line);
        match &parsed {
            ParsedLine::EnteringDir(dir) => {
                self.current_subdir.clone_from(dir);
                self.live_dirs_visited = self.live_dirs_visited.saturating_add(1);
            }
            ParsedLine::FileCompressed {
                original_bytes,
                compressed_bytes,
                ..
            } => {
                self.live_files_compressed = self.live_files_compressed.saturating_add(1);
                self.live_original_bytes = self.live_original_bytes.saturating_add(*original_bytes);
                self.live_compressed_bytes =
                    self.live_compressed_bytes.saturating_add(*compressed_bytes);
            }
            ParsedLine::FileUncompressed(_) => {
                self.live_files_compressed = self.live_files_compressed.saturating_add(1);
            }
            ParsedLine::FileError(_) => {
                self.error_count = self.error_count.saturating_add(1);
            }
            ParsedLine::SummaryFiles { files, directories } => {
                self.summary_files = Some(*files);
                self.summary_directories = Some(*directories);
            }
            ParsedLine::SummaryBytes {
                original_bytes,
                compressed_bytes,
            } => {
                self.summary_original_bytes = Some(*original_bytes);
                self.summary_compressed_bytes = Some(*compressed_bytes);
            }
            ParsedLine::SummaryRatio(ratio) => {
                self.summary_ratio = Some(*ratio);
            }
            ParsedLine::Other => {}
        }
        parsed
    }

    pub fn add_external_errors(&mut self, count: u64) {
        self.error_count = self.error_count.saturating_add(count);
    }

    /// Closes the current `compact.exe` call: its totals move into [`Self::finished_batches`]
    /// and the next call starts from zero (its summary describes only itself). Errors, the
    /// visited count and the current folder carry on.
    pub fn finish_batch(&mut self) {
        let done = &mut self.finished_batches;
        done.batches = done.batches.saturating_add(1);
        done.files = done
            .files
            .saturating_add(self.summary_files.unwrap_or(self.live_files_compressed));
        done.original_bytes = done.original_bytes.saturating_add(
            self.summary_original_bytes
                .unwrap_or(self.live_original_bytes),
        );
        done.compressed_bytes = done.compressed_bytes.saturating_add(
            self.summary_compressed_bytes
                .unwrap_or(self.live_compressed_bytes),
        );
        self.live_files_compressed = 0;
        self.live_original_bytes = 0;
        self.live_compressed_bytes = 0;
        self.summary_files = None;
        self.summary_directories = None;
        self.summary_original_bytes = None;
        self.summary_compressed_bytes = None;
        self.summary_ratio = None;
    }

    pub fn effective_files(&self) -> u64 {
        self.finished_batches
            .files
            .saturating_add(self.summary_files.unwrap_or(self.live_files_compressed))
    }

    pub fn effective_directories(&self) -> u64 {
        self.summary_directories.unwrap_or(self.live_dirs_visited)
    }

    pub fn effective_original_bytes(&self) -> u64 {
        self.finished_batches.original_bytes.saturating_add(
            self.summary_original_bytes
                .unwrap_or(self.live_original_bytes),
        )
    }

    pub fn effective_compressed_bytes(&self) -> u64 {
        self.finished_batches.compressed_bytes.saturating_add(
            self.summary_compressed_bytes
                .unwrap_or(self.live_compressed_bytes),
        )
    }

    pub fn effective_saved_bytes(&self) -> u64 {
        self.effective_original_bytes()
            .saturating_sub(self.effective_compressed_bytes())
    }

    pub fn effective_ratio(&self) -> f64 {
        if self.finished_batches.batches == 0
            && let Some(r) = self.summary_ratio
        {
            return r;
        }
        let orig = self.effective_original_bytes();
        let comp = self.effective_compressed_bytes();
        if comp == 0 {
            1.0
        } else {
            orig as f64 / comp as f64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_add_up_and_each_summary_counts_once() {
        let first = "\
 Compressing files in C:\\x\\

a.txt                   1000 :      100 = 10,0 to 1 [OK]

1 files within 1 directories were compressed.
1.000 total bytes of data are stored in 100 bytes.
The compression ratio is 10,0 to 1.
";
        let second = "\
 Compressing files in C:\\x\\

song.ogg                 500 :      500 = 1,0 to 1 [OK]
locked.sys [ERR]
";
        let mut acc = FolderParseAccumulator::default();
        for line in first.lines() {
            acc.ingest(line);
        }
        acc.finish_batch();
        for line in second.lines() {
            acc.ingest(line);
        }
        // Second batch has no summary yet: its live counts add to the first batch's summary.
        assert_eq!(acc.effective_files(), 2);
        assert_eq!(acc.effective_original_bytes(), 1500);
        assert_eq!(acc.effective_compressed_bytes(), 600);
        acc.finish_batch();
        assert_eq!(acc.finished_batches.batches, 2);
        assert_eq!(acc.effective_files(), 2);
        assert_eq!(acc.effective_saved_bytes(), 900);
        assert!((acc.effective_ratio() - 2.5).abs() < 1e-9);
        assert_eq!(acc.error_count, 1);
        assert_eq!(acc.live_dirs_visited, 2);
    }

    #[test]
    fn parses_real_windows_en_us_with_pt_br_number_format() {
        let sample = "\
 Compressing files in C:\\test\\probe\\

a.txt                   65002 :      8192 = 7,9 to 1 [OK]
my file with spaces.bin 123456 :     32768 = 3,8 to 1 [OK]
locked.sys [ERR]

2 files within 2 directories were compressed.
104.004 total bytes of data are stored in 12.288 bytes.
The compression ratio is 8,5 to 1.
";
        let mut acc = FolderParseAccumulator::default();
        for line in sample.lines() {
            acc.ingest(line);
        }

        assert_eq!(acc.current_subdir, r"C:\test\probe\");
        assert_eq!(acc.live_dirs_visited, 1);
        assert_eq!(acc.effective_files(), 2);
        assert_eq!(acc.effective_directories(), 2);
        assert_eq!(acc.effective_original_bytes(), 104_004);
        assert_eq!(acc.effective_compressed_bytes(), 12_288);
        assert_eq!(acc.effective_saved_bytes(), 91_716);
        assert!((acc.effective_ratio() - 8.5).abs() < 0.01);
        assert_eq!(acc.error_count, 1);
    }

    #[test]
    fn parses_en_us_comma_thousands_and_dot_decimal() {
        let sample = "\
1,234 files within 56 directories were compressed.
10,485,760 total bytes of data are stored in 6,291,456 bytes.
The compression ratio is 1.7 to 1.
";
        let mut acc = FolderParseAccumulator::default();
        for line in sample.lines() {
            acc.ingest(line);
        }
        assert_eq!(acc.effective_files(), 1_234);
        assert_eq!(acc.effective_directories(), 56);
        assert_eq!(acc.effective_original_bytes(), 10_485_760);
        assert_eq!(acc.effective_compressed_bytes(), 6_291_456);
        assert_eq!(acc.effective_saved_bytes(), 4_194_304);
        assert!((acc.effective_ratio() - 1.7).abs() < 0.01);
    }

    #[test]
    fn parses_second_run_zero_files() {
        let sample = "\
0 files within 2 directories were compressed.
0 total bytes of data are stored in 0 bytes.
The compression ratio is 1,0 to 1.
";
        let mut acc = FolderParseAccumulator::default();
        for line in sample.lines() {
            acc.ingest(line);
        }
        assert_eq!(acc.effective_files(), 0);
        assert_eq!(acc.effective_saved_bytes(), 0);
        assert!((acc.effective_ratio() - 1.0).abs() < 0.01);
    }

    #[test]
    fn parses_real_uncompress_output_and_counts_subdirs() {
        let sample = "\
 Uncompressing files in C:\\test\\probe\\

a.txt [OK]

 Uncompressing files in C:\\test\\probe\\sub\\

b.txt [OK]

2 files within 2 directories were uncompressed.
";
        let mut acc = FolderParseAccumulator::default();
        for line in sample.lines() {
            acc.ingest(line);
        }
        assert_eq!(acc.live_dirs_visited, 2);
        assert_eq!(acc.effective_files(), 2);
        assert_eq!(acc.effective_directories(), 2);
    }

    #[test]
    fn effective_directories_falls_back_to_live_dirs_visited_without_summary() {
        let mut acc = FolderParseAccumulator::default();
        acc.ingest(r" Compressing files in C:\A\");
        acc.ingest(r" Compressing files in C:\A\B\");
        assert_eq!(acc.summary_directories, None);
        assert_eq!(acc.effective_directories(), 2);

        acc.add_external_errors(3);
        assert_eq!(acc.error_count, 3);
    }
}

#[cfg(test)]
mod failure_tests {
    use super::parse_failure_line;

    #[test]
    fn failure_lines_split_into_name_and_reason() {
        assert_eq!(
            parse_failure_line("locked excl.txt: The process cannot access the file: in use.\r\n"),
            Some((
                "locked excl.txt",
                "The process cannot access the file: in use."
            ))
        );
        assert_eq!(parse_failure_line("Out of memory."), None);
        assert_eq!(parse_failure_line(": Access is denied."), None);
        assert_eq!(parse_failure_line("a.txt: "), None);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::parse_localized_u64;

    /// `n` with a thousands separator every three digits (`1.048.576`, `1,048,576`, NBSP).
    fn grouped(n: u64, sep: char) -> String {
        let digits = n.to_string();
        let mut out = String::new();
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push(sep);
            }
            out.push(ch);
        }
        out
    }

    proptest! {
        #[test]
        fn localized_numbers_read_back_in_any_locale(
            n in any::<u64>(),
            sep in prop::sample::select(vec!['.', ',', '\u{a0}', '_']),
        ) {
            prop_assert_eq!(parse_localized_u64(&grouped(n, sep)), Some(n));
            prop_assert_eq!(parse_localized_u64(&format!(" {} ", grouped(n, sep))), Some(n));
        }

        #[test]
        fn a_letter_makes_the_token_invalid(n in any::<u64>(), letter in "[a-zA-Z]") {
            prop_assert_eq!(parse_localized_u64(&format!("{n}{letter}")), None);
        }
    }
}
