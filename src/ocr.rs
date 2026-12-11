//! Local OCR via `tesseract` with strict language-spec validation and bounded execution.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const MAX_LANG_SPEC_BYTES: usize = 64;
const LIST_LANGS_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_LANGS_MAX_STDOUT: usize = 64 * 1024;
const LIST_LANGS_MAX_STDERR: usize = 16 * 1024;
const OCR_TIMEOUT: Duration = Duration::from_secs(30);
const OCR_MAX_STDOUT: usize = 4 * 1024 * 1024;
const OCR_MAX_STDERR: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResult {
    pub text: String,
    pub language: String,
    pub duration_ms: u64,
    pub engine: String,
}

/// Validates a Tesseract language specification such as `"eng"`, `"eng+deu"`, or `"chi_sim"`.
///
/// Rules:
/// - Non-empty and at most 64 bytes
/// - First character is ASCII alphanumeric
/// - Remaining characters are ASCII alphanumeric, `'_'`, `'+'`, or `'-'`
/// - Never contains `".."` or `"--"`
pub fn is_valid_lang_spec(lang: &str) -> bool {
    if lang.is_empty() || lang.len() > MAX_LANG_SPEC_BYTES {
        return false;
    }
    if lang.contains("..") || lang.contains("--") {
        return false;
    }
    let mut chars = lang.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
}

/// Parses the output of `tesseract --list-langs`, skipping the header line and `osd`,
/// returning sorted, deduplicated language codes.
pub fn parse_tesseract_langs(output: &str) -> Vec<String> {
    let mut langs = Vec::new();
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("List of available languages")
            || line.contains("available languages")
            || line.eq_ignore_ascii_case("osd")
        {
            continue;
        }
        if is_valid_lang_spec(line) {
            langs.push(line.to_string());
        }
    }
    langs.sort();
    langs.dedup();
    langs
}

/// Returns whether an executable `tesseract` binary is available in `PATH`.
pub fn tesseract_installed() -> bool {
    find_executable_in_path("tesseract").is_some()
}

fn find_executable_in_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111 != 0)
        {
            return Some(candidate);
        }
    }
    None
}

/// Lists installed Tesseract language packs, falling back to `["eng"]` if unavailable.
pub fn available_languages() -> Vec<String> {
    let Some(out) = maprisma_kit::cmd::run_bounded_output(
        "tesseract",
        &["--list-langs"],
        LIST_LANGS_TIMEOUT,
        LIST_LANGS_MAX_STDOUT,
        LIST_LANGS_MAX_STDERR,
    ) else {
        return vec!["eng".into()];
    };
    if !out.status.success() {
        return vec!["eng".into()];
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let parsed = parse_tesseract_langs(&stdout);
    if parsed.is_empty() {
        vec!["eng".into()]
    } else {
        parsed
    }
}

/// Resolves a requested `+`-separated language spec against installed languages.
///
/// Keeps only installed languages (preserving order and deduplicating). If none match,
/// falls back to `"eng"` when installed, else the first installed language, else `"eng"`.
pub fn resolve_lang_spec(requested: &str, installed: &[String]) -> String {
    let installed_set: HashSet<&str> = installed.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut matched = Vec::new();

    for part in requested.split('+') {
        let code = part.trim();
        if !code.is_empty() && installed_set.contains(code) && seen.insert(code) {
            matched.push(code);
        }
    }

    if !matched.is_empty() {
        return matched.join("+");
    }

    if installed_set.contains("eng") {
        "eng".into()
    } else if let Some(first) = installed.first() {
        first.clone()
    } else {
        "eng".into()
    }
}

/// Normalizes OCR output text:
/// - Converts `\r\n` and `\r` to `\n`
/// - Trims trailing whitespace on every line
/// - Collapses runs of 3+ consecutive newlines (2+ blank lines) into 2 newlines
/// - Trims leading and trailing whitespace
pub fn clean_ocr_text(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut blank_run: usize = 0;

    for (idx, line) in normalized.lines().enumerate() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            if idx > 0 && !out.is_empty() {
                out.push('\n');
            }
            out.push_str(trimmed);
        }
    }

    out.trim().to_string()
}

/// Runs `tesseract` OCR on `image_path` with the requested language spec.
pub fn run_ocr(image_path: &Path, lang: &str) -> Result<OcrResult, String> {
    let meta = std::fs::metadata(image_path)
        .map_err(|e| format!("Image file not accessible ({}): {e}", image_path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "Image path is not a regular file: {}",
            image_path.display()
        ));
    }
    let path_str = image_path
        .to_str()
        .ok_or_else(|| "Image path is not valid UTF-8".to_string())?;

    if !is_valid_lang_spec(lang) {
        return Err(format!("Invalid OCR language specification: {lang:?}"));
    }

    if !tesseract_installed() {
        return Err(
            "Tesseract OCR is not installed. Install `tesseract` and language packs (e.g. `tesseract-data-eng`)."
                .into(),
        );
    }

    let installed = available_languages();
    let resolved = resolve_lang_spec(lang, &installed);
    if !is_valid_lang_spec(&resolved) {
        return Err(format!("Resolved OCR language is invalid: {resolved:?}"));
    }

    let start = Instant::now();
    let output = maprisma_kit::cmd::run_bounded_output(
        "tesseract",
        &[path_str, "stdout", "-l", &resolved, "--psm", "3"],
        OCR_TIMEOUT,
        OCR_MAX_STDOUT,
        OCR_MAX_STDERR,
    )
    .ok_or_else(|| {
        "Tesseract OCR failed to run, timed out after 30s, or exceeded the 4 MiB output limit."
            .to_string()
    })?;

    let duration_ms = start.elapsed().as_millis() as u64;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(format!("Tesseract OCR failed: {detail}"));
    }

    let raw_text = String::from_utf8_lossy(&output.stdout);
    let text = clean_ocr_text(&raw_text);

    Ok(OcrResult {
        text,
        language: resolved,
        duration_ms,
        engine: "tesseract".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_lang_specs() {
        assert!(is_valid_lang_spec("eng"));
        assert!(is_valid_lang_spec("eng+deu"));
        assert!(is_valid_lang_spec("chi_sim"));
        assert!(is_valid_lang_spec("srp-latn+eng"));
        assert!(is_valid_lang_spec("a"));

        assert!(!is_valid_lang_spec(""));
        assert!(!is_valid_lang_spec("-l"));
        assert!(!is_valid_lang_spec("--psm"));
        assert!(!is_valid_lang_spec("eng--deu"));
        assert!(!is_valid_lang_spec("../etc/passwd"));
        assert!(!is_valid_lang_spec("eng..deu"));
        assert!(!is_valid_lang_spec("eng deu"));
        assert!(!is_valid_lang_spec("eng;id"));
        assert!(!is_valid_lang_spec("_eng"));
        assert!(!is_valid_lang_spec("+eng"));
        assert!(!is_valid_lang_spec(&"a".repeat(65)));
        assert!(is_valid_lang_spec(&"a".repeat(64)));
    }

    #[test]
    fn parses_tesseract_list_langs_output() {
        let sample = "\
List of available languages in \"/usr/share/tessdata/\" (5):
osd
deu
eng
fra
deu
chi_sim
";
        let langs = parse_tesseract_langs(sample);
        assert_eq!(langs, vec!["chi_sim", "deu", "eng", "fra"]);
    }

    #[test]
    fn resolves_lang_specs_with_fallbacks() {
        let installed = vec!["deu".into(), "eng".into(), "fra".into()];
        assert_eq!(resolve_lang_spec("eng+deu", &installed), "eng+deu");
        assert_eq!(resolve_lang_spec("eng+jpn+deu+eng", &installed), "eng+deu");
        assert_eq!(resolve_lang_spec("jpn+kor", &installed), "eng");

        let no_eng = vec!["deu".into(), "fra".into()];
        assert_eq!(resolve_lang_spec("jpn", &no_eng), "deu");

        let empty: Vec<String> = Vec::new();
        assert_eq!(resolve_lang_spec("deu", &empty), "eng");
    }

    #[test]
    fn cleans_ocr_text_whitespace_and_blank_lines() {
        let raw = "  \r\n  Hello world   \r\n\r\n\r\n\r\nSecond paragraph  \t \n\n\nThird line   \n  \n";
        let cleaned = clean_ocr_text(raw);
        assert_eq!(cleaned, "Hello world\n\nSecond paragraph\n\nThird line");
    }

    #[test]
    fn clean_ocr_text_preserves_single_and_double_newlines() {
        let raw = "Line 1\nLine 2\n\nPara 2";
        assert_eq!(clean_ocr_text(raw), "Line 1\nLine 2\n\nPara 2");
    }
}
