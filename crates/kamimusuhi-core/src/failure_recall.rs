//! Pure 0ms failure-triggered experience recall contract.
//!
//! No model call and no memory write: a tool failure is detected from its
//! typed outcome (never from prose inside a successful result), an error
//! signature is extracted, and past resolutions are formatted within strict
//! UTF-8 character budgets.
//!
//! Everything here is deterministic and total: arbitrary Unicode input and
//! degenerate budgets must never panic.

use std::collections::BTreeSet;

/// Upper bound on the number of tokens in an extracted signature.
const MAX_SIGNATURE_TOKENS: usize = 16;

/// Typed tool outcome. Failure recall triggers ONLY on `Failed`; an `Ok`
/// result never triggers, even if its payload would contain error-like prose.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ToolOutcome {
    /// The tool succeeded. There is no payload in which a failure could hide.
    Ok,
    /// The tool failed, with structured diagnostic fields.
    Failed {
        tool_name: String,
        error_kind: String,
        detail: String,
    },
}

/// Deterministic, de-duplicated token list extracted from a failure.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ErrorSignature {
    pub tokens: Vec<String>,
}

/// A past failure resolution available for recall.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailureCase {
    pub tool_name: String,
    pub error_signature: ErrorSignature,
    pub resolution: String,
}

/// Generic words that carry no recall value.
const NOISE: &[&str] = &[
    "error", "failed", "failure", "file", "path", "timeout", "null", "true", "false", "none",
    "unknown", "the", "a", "an", "to", "of", "in", "on", "at", "for", "with", "and", "or", "is",
    "was", "not",
];

/// Split into runs of alphanumeric/underscore characters, preserving case.
fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else if !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// `*Error` / `*Exception` class names, in any casing style.
fn is_error_class(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.ends_with("error") || lower.ends_with("exception")
}

/// `UPPER_SNAKE` codes such as `ENOENT` or `CONNECTION_RESET`.
fn is_upper_snake(token: &str) -> bool {
    let chars = token.chars();
    let mut has_upper = false;
    let mut has_underscore = false;
    let mut count = 0usize;
    for ch in chars {
        count += 1;
        match ch {
            c if c.is_ascii_uppercase() => has_upper = true,
            '_' => has_underscore = true,
            c if c.is_ascii_digit() => {}
            _ => return false,
        }
    }
    has_upper && (has_underscore || count >= 3)
}

/// Extract an error signature from a typed outcome.
///
/// Returns `None` for [`ToolOutcome::Ok`], so a successful `read_file` result
/// can never trigger failure recall. For a failure, class tokens and
/// `UPPER_SNAKE` codes come first, followed by salient keywords; generic noise
/// is filtered and the list is bounded to [`MAX_SIGNATURE_TOKENS`] entries.
/// An informative failure with no usable tokens yields an empty token list.
pub fn extract_error_signature(outcome: &ToolOutcome) -> Option<ErrorSignature> {
    let ToolOutcome::Failed {
        tool_name,
        error_kind,
        detail,
    } = outcome
    else {
        return None;
    };

    let mut tokens: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut add = |token: String| {
        let key = token.to_lowercase();
        if NOISE.contains(&key.as_str()) || token.chars().count() < 3 || !seen.insert(key) {
            return;
        }
        tokens.push(token);
    };

    let fields = [tool_name.as_str(), error_kind.as_str(), detail.as_str()];

    // Error classes and codes are the strongest signal, so they come first.
    for field in fields {
        for raw in tokenize(field) {
            if is_error_class(&raw) || is_upper_snake(&raw) {
                add(raw);
            }
        }
    }
    // Then salient non-generic keywords, preserving their original casing.
    for field in fields {
        for raw in tokenize(field) {
            if is_error_class(&raw) || is_upper_snake(&raw) || !raw.chars().all(char::is_alphabetic)
            {
                continue;
            }
            add(raw);
        }
    }

    tokens.truncate(MAX_SIGNATURE_TOKENS);
    Some(ErrorSignature { tokens })
}

/// Largest byte index `<= max` that lies on a UTF-8 character boundary.
/// `str::floor_char_boundary` is total, so slicing the returned prefix always
/// succeeds, including for Japanese text and emoji.
fn truncate_to_boundary(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

/// Format past matching failure resolutions deterministically.
///
/// Each hint is clamped to `case_char_budget` bytes and the accumulated output
/// to `turn_char_budget` bytes, always cutting on a UTF-8 char boundary. Inputs
/// containing multibyte characters or arbitrary budgets are safe.
pub fn format_failure_hints(
    cases: &[FailureCase],
    turn_char_budget: usize,
    case_char_budget: usize,
) -> String {
    let mut out = String::new();
    for case in cases {
        let tokens = case.error_signature.tokens.join(", ");
        let hint = if tokens.is_empty() {
            format!("{}: {}", case.tool_name, case.resolution)
        } else {
            format!("{} [{}]: {}", case.tool_name, tokens, case.resolution)
        };
        let hint = truncate_to_boundary(&hint, case_char_budget);
        let separator = if out.is_empty() { "" } else { "\n" };

        // Leave room for the separator before checking whether this hint fits.
        let remaining = turn_char_budget.saturating_sub(out.len());
        if remaining <= separator.len() {
            break;
        }
        let piece = truncate_to_boundary(hint, remaining - separator.len());
        if piece.is_empty() {
            break;
        }
        out.push_str(separator);
        out.push_str(piece);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(kind: &str, detail: &str) -> ToolOutcome {
        ToolOutcome::Failed {
            tool_name: "read_file".into(),
            error_kind: kind.into(),
            detail: detail.into(),
        }
    }

    #[test]
    fn ok_does_not_trigger() {
        assert!(extract_error_signature(&ToolOutcome::Ok).is_none());
    }

    #[test]
    fn failed_triggers() {
        let sig = extract_error_signature(&failed("IoError", "ENOENT no such file")).unwrap();
        assert!(sig.tokens.iter().any(|t| t == "IoError" || t == "ENOENT"));
    }

    #[test]
    fn generic_noise_is_filtered_and_tokens_are_bounded() {
        let detail = "error failed failure file path timeout null true false ".repeat(20);
        let sig = extract_error_signature(&failed("failed", &detail)).unwrap();
        assert!(sig.tokens.is_empty());
        assert!(sig.tokens.len() <= MAX_SIGNATURE_TOKENS);
    }

    #[test]
    fn hints_respect_budgets_and_char_boundaries() {
        let cases = vec![FailureCase {
            tool_name: "読み取り".into(),
            error_signature: ErrorSignature {
                tokens: vec!["ENOENT".into()],
            },
            resolution: "ファイルが見つかりません 😢".into(),
        }];
        for turn in 0..80 {
            for case_budget in 0..40 {
                let out = format_failure_hints(&cases, turn, case_budget);
                assert!(out.len() <= turn);
                assert!(out.is_char_boundary(out.len()));
            }
        }
    }
}
