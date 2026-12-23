use sha2::{Digest, Sha256};

/// Mirrors the OpenCode plugin's failure normalization so service-side and
/// legacy fingerprints agree for the same failure.
pub fn normalize_failure_text(text: &str) -> String {
    let lowered = text.to_lowercase();
    // collapse hex/decimal volatile values without regex dependency
    let mut collapsed = String::with_capacity(lowered.len());
    let bytes = lowered.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if lowered[i..].starts_with("0x") {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            if j > i + 2 {
                collapsed.push_str("0x#");
                i = j;
                continue;
            }
        }
        let ch = lowered[i..].chars().next().unwrap();
        if ch.is_ascii_hexdigit() && ch.is_ascii_digit() {
            // hex run of 8+ chars (other than handled 0x)
            let run_end = {
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                    j += 1;
                }
                j
            };
            if run_end - i >= 8 {
                collapsed.push('#');
                i = run_end;
                continue;
            }
        }
        if ch.is_ascii_digit() {
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            collapsed.push('#');
            i = j;
            continue;
        }
        collapsed.push(ch);
        i += ch.len_utf8();
    }
    collapsed.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn hash16(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..16].to_string()
}

pub fn build_error_fingerprint(tool: &str, target: &str, error: &str) -> String {
    hash16(&format!(
        "{}|{}|{}",
        tool,
        normalize_failure_text(target),
        normalize_failure_text(error)
    ))
}

pub fn build_correction_fingerprint(content: &str) -> String {
    hash16(&normalize_failure_text(content))
}

pub fn normalize_task_signature(text: &str) -> String {
    let collapsed = text
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = collapsed.trim_matches(|c: char| {
        c == '"' || c == '\'' || c == '`' || c == '.' || c == '!' || c == '?'
    });
    trimmed.chars().take(160).collect()
}

pub fn sanitize_fingerprint(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    if cleaned.is_empty() {
        hash16(raw)
    } else {
        cleaned.chars().take(32).collect()
    }
}

pub fn safe_token(raw: &str, max: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let out: String = cleaned.chars().take(max).collect();
    if out.is_empty() {
        "x".to_string()
    } else {
        out
    }
}

pub fn one_line(text: &str, max_chars: usize) -> String {
    let clean = text
        .replace("<!--", "<!—")
        .replace("-->", "—>")
        .replace('`', "'")
        .replace(['\r', '\n', '\t'], " ");
    clean
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_across_volatile_values() {
        let a = build_error_fingerprint("bash", "cargo test", "failed exit 101 at 0xdeadbeef12");
        let b = build_error_fingerprint("bash", "cargo test", "failed exit 202 at 0x1a2b3c4d5e");
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn fingerprint_changes_with_tool_or_target() {
        let a = build_error_fingerprint("bash", "cargo test", "failed");
        let b = build_error_fingerprint("edit", "cargo test", "failed");
        assert_ne!(a, b);
    }

    #[test]
    fn task_signature_normalizes_case_space_and_punctuation() {
        assert_eq!(
            normalize_task_signature("  Fix   THE bug!! "),
            "fix the bug"
        );
        assert_eq!(normalize_task_signature("   "), "");
    }

    #[test]
    fn sanitize_handles_unsafe_chars() {
        assert_eq!(sanitize_fingerprint("AbC/12"), "abc12");
        assert_eq!(sanitize_fingerprint("///").len(), 16);
    }
}
