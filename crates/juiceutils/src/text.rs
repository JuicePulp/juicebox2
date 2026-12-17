use crate::ids::is_valid_id_component;

/// Shortens `value` to at most `max_chars` characters, ending in `...` when it
/// was cut.
#[must_use]
pub fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let truncated: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{truncated}...")
}

/// Extension without the dot, or `bin` when the name has none.
#[must_use]
pub fn extract_extension(filename: &str) -> &str {
    std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
}

/// Lowercased extension when it is a safe path component, else `bin`.
#[must_use]
pub fn safe_extension(filename: &str) -> String {
    let ext = extract_extension(filename);
    if is_valid_id_component(ext) {
        ext.to_ascii_lowercase()
    } else {
        "bin".into()
    }
}

/// Escapes the five characters that change HTML structure.
#[must_use]
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_all_structural_characters() {
        assert_eq!(
            escape_html(r#"<a href="x">&'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn truncates_only_when_over_the_limit() {
        assert_eq!(truncate_chars("short", 10), "short");
        assert_eq!(truncate_chars("exactly-10", 10), "exactly-10");
        assert_eq!(truncate_chars("abcdefghijk", 10), "abcdefghi...");
        assert_eq!(truncate_chars("anything", 0), "...");
    }

    #[test]
    fn extensions_are_extracted_and_sanitized() {
        assert_eq!(extract_extension("test.png"), "png");
        assert_eq!(extract_extension("file.tar.gz"), "gz");
        assert_eq!(extract_extension("noext"), "bin");
        assert_eq!(safe_extension("test.PNG"), "png");
        assert_eq!(safe_extension("file.tar.gz"), "gz");
        assert_eq!(safe_extension("weird.e@t"), "bin");
        assert_eq!(safe_extension("noext"), "bin");
    }
}
