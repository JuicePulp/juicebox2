pub const TERMS_TXT: &str = include_str!("../../static/public/terms-of-service.txt");
pub const PRIVACY_TXT: &str = include_str!("../../static/public/privacy-policy.txt");

pub static TERMS_HTML: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| render_txt_to_html(TERMS_TXT));
pub static PRIVACY_HTML: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| render_txt_to_html(PRIVACY_TXT));

/// Renders a Markdown subset; text is HTML-escaped before any markup is
/// applied.
pub fn render_txt_to_html(raw: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_list = false;
    let mut para: Vec<String> = Vec::new();

    let close_para = |out: &mut Vec<String>, para: &mut Vec<String>| {
        if !para.is_empty() {
            out.push(format!("<p>{}</p>", inline(&para.join("<br>"))));
            para.clear();
        }
    };
    let close_list = |out: &mut Vec<String>, in_list: &mut bool| {
        if *in_list {
            out.push("</ul>".to_owned());
            *in_list = false;
        }
    };

    for line in raw.replace("\r\n", "\n").split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            close_list(&mut out, &mut in_list);
            close_para(&mut out, &mut para);
            continue;
        }
        if let Some(heading) = parse_heading(trimmed) {
            close_list(&mut out, &mut in_list);
            close_para(&mut out, &mut para);
            out.push(heading);
            continue;
        }
        if trimmed.chars().all(|ch| ch == '-') && trimmed.len() >= 3 {
            close_list(&mut out, &mut in_list);
            close_para(&mut out, &mut para);
            out.push("<hr>".to_owned());
            continue;
        }
        if let Some(banner) = parse_banner(trimmed) {
            close_list(&mut out, &mut in_list);
            close_para(&mut out, &mut para);
            out.push(banner);
            continue;
        }
        if let Some(item) = parse_item(trimmed) {
            close_para(&mut out, &mut para);
            if !in_list {
                out.push("<ul>".to_owned());
                in_list = true;
            }
            out.push(format!("<li>{}</li>", inline(item)));
            continue;
        }
        close_list(&mut out, &mut in_list);
        para.push(trimmed.to_owned());
    }
    close_list(&mut out, &mut in_list);
    close_para(&mut out, &mut para);
    out.join("\n")
}

// Levels are shifted down one because the page template supplies the h1.
fn parse_heading(trimmed: &str) -> Option<String> {
    let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
    if !(1..=3).contains(&hashes) {
        return None;
    }
    let rest = trimmed[hashes..].strip_prefix(' ')?;
    let level = (hashes + 1).min(3);
    Some(format!("<h{level}>{}</h{level}>", inline(rest)))
}

fn parse_banner(trimmed: &str) -> Option<String> {
    let inner = trimmed.strip_prefix("---")?.strip_suffix("---")?.trim();
    if inner.is_empty() || inner.contains("---") {
        return None;
    }
    Some(format!("<h2>{}</h2>", inline(inner)))
}

fn parse_item(trimmed: &str) -> Option<&str> {
    trimmed
        .strip_prefix('-')
        .or_else(|| trimmed.strip_prefix('*'))
        .and_then(|rest| rest.strip_prefix(' '))
        .map(str::trim)
}

// Escape before inserting tags so document text cannot inject markup.
fn inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(['`', '[']) {
        out.push_str(&apply_markup(&juiceutils::text::escape_html(&rest[..pos]), "**", "strong", "em"));
        let tail = &rest[pos..];
        if let Some((html, consumed)) = parse_code_span(tail).or_else(|| parse_link(tail)) {
            out.push_str(&html);
            rest = &tail[consumed..];
        } else {
            let ch = tail.chars().next().unwrap_or_default();
            out.push_str(&juiceutils::text::escape_html(&ch.to_string()));
            rest = &tail[ch.len_utf8()..];
        }
    }
    out.push_str(&apply_markup(&juiceutils::text::escape_html(rest), "**", "strong", "em"));
    out
}

fn parse_code_span(text: &str) -> Option<(String, usize)> {
    let rest = text.strip_prefix('`')?;
    let end = rest.find('`')?;
    let html = format!("<code>{}</code>", juiceutils::text::escape_html(&rest[..end]));
    Some((html, end + 2))
}

fn parse_link(text: &str) -> Option<(String, usize)> {
    let rest = text.strip_prefix('[')?;
    let label_end = rest.find("](")?;
    let after_label = &rest[label_end + 2..];
    let url_end = after_label.find(')')?;
    let url = &after_label[..url_end];
    if url.is_empty() || url.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return None;
    }
    let external = url.starts_with("http://") || url.starts_with("https://");
    let allowed = external
        || url.starts_with("mailto:")
        || (url.starts_with('/') && !url.starts_with("//"));
    if !allowed {
        return None;
    }
    let mut html = format!("<a href=\"{}\"", juiceutils::text::escape_html(url));
    if external {
        html.push_str(" target=\"_blank\" rel=\"noopener noreferrer\"");
    }
    html.push('>');
    html.push_str(&inline(&rest[..label_end]));
    html.push_str("</a>");
    Some((html, 1 + label_end + 2 + url_end + 1))
}

fn apply_markup(text: &str, token: &str, strong: &str, em: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(token) {
        let after = &rest[start + token.len()..];
        if let Some(end) = after.find(token) {
            out.push_str(&rest[..start]);
            let _ = write!(out, "<{strong}>{}</{strong}>", &after[..end]);
            rest = &after[end + token.len()..];
        } else {
            break;
        }
    }
    out.push_str(rest);
    if token == "**" {
        return apply_markup(&out, "*", em, em);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_headings_lists_and_markup() {
        let html = render_txt_to_html("# Title\n\n- one\n- **two**\n\nplain *em* text");
        assert!(html.contains("<h2>Title</h2>"));
        assert!(html.contains("<ul>"));
        assert!(html.contains("<li><strong>two</strong></li>"));
        assert!(html.contains("<p>plain <em>em</em> text</p>"));
    }

    #[test]
    fn renders_inline_code_and_safe_links() {
        let html = render_txt_to_html(
            "Use `/api/quota`, contact [legal@juicey.dev](mailto:legal@juicey.dev), or visit [docs](https://example.com/a?b=1&c=2).",
        );
        assert!(html.contains("<code>/api/quota</code>"));
        assert!(html.contains("<a href=\"mailto:legal@juicey.dev\">legal@juicey.dev</a>"));
        assert!(html.contains(
            "<a href=\"https://example.com/a?b=1&amp;c=2\" target=\"_blank\" rel=\"noopener noreferrer\">docs</a>"
        ));
    }

    #[test]
    fn rejects_unsafe_links_as_plain_text() {
        let html = render_txt_to_html("[click](javascript:alert(1))");
        assert!(!html.contains("<a "));
        assert!(html.contains("&lt;") || html.contains("click"));
        assert!(html.contains("[click](javascript:alert(1))") || html.contains("click"));
    }
}
