//! File-type conversion helpers: HTML extraction, JSON/CSV to readable text.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

static STRIKE_TAGS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        "script", "style", "noscript", "nav", "footer", "header", "aside", "svg", "template",
        "form", "iframe",
    ]
    .iter()
    .map(|tag| {
        Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).expect("tag regex must compile")
    })
    .collect()
});

static HTML_COMMENT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<!--.*?-->").expect("comment regex"));
static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));
static META_DESC_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?is)<meta[^>]+name\s*=\s*["']description["'][^>]*content\s*=\s*["']([^"']*)["']"#,
    )
    .expect("meta desc regex")
});
static META_DESC_REV_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?is)<meta[^>]+content\s*=\s*["']([^"']*)["'][^>]*name\s*=\s*["']description["']"#,
    )
    .expect("meta desc reverse regex")
});
static CANONICAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<link[^>]+rel\s*=\s*["']canonical["'][^>]*href\s*=\s*["']([^"']+)["']"#)
        .expect("canonical regex")
});
static HEADING_OPEN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<h([1-6])[^>]*>").expect("heading open regex"));
static HEADING_CLOSE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)</h[1-6]\s*>").expect("heading close regex"));
static BR_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<br\s*/?>").expect("br regex"));
static LI_OPEN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<li[^>]*>").expect("li open regex"));
static BLOCK_CLOSE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)</(p|div|li|tr|section|article|blockquote|pre|ul|ol)\s*>")
        .expect("block close regex")
});
static ANY_TAG: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^>]+>").expect("any tag regex"));
static MULTI_BLANK: Lazy<Regex> = Lazy::new(|| Regex::new(r"\n{3,}").expect("multi blank regex"));

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HtmlDoc {
    pub title: String,
    pub description: String,
    pub canonical: Option<String>,
    pub markdown: String,
}

pub fn decode_entities(input: &str) -> String {
    let mut out = input
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'");
    let re = Regex::new(r"&#x?([0-9a-fA-F]+);").expect("entity regex");
    out = re
        .replace_all(&out, |caps: &regex::Captures| {
            let raw = &caps[1];
            let code = if caps[0].to_ascii_lowercase().starts_with("&#x") {
                u32::from_str_radix(raw, 16).ok()
            } else {
                raw.parse::<u32>().ok()
            };
            code.and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_default()
        })
        .into_owned();
    out
}

fn clean_inline(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn extract_html(html: &str, base_url: &str) -> HtmlDoc {
    let title = TITLE_RE
        .captures(html)
        .map(|c| clean_inline(&decode_entities(&c[1])))
        .unwrap_or_default();
    let description = META_DESC_RE
        .captures(html)
        .or_else(|| META_DESC_REV_RE.captures(html))
        .map(|c| clean_inline(&decode_entities(&c[1])))
        .unwrap_or_default();
    let canonical = CANONICAL_RE
        .captures(html)
        .map(|c| resolve_url(base_url, c[1].trim()))
        .filter(|u| !u.is_empty());

    let mut body = HTML_COMMENT.replace_all(html, " ").into_owned();
    for re in STRIKE_TAGS.iter() {
        body = re.replace_all(&body, " ").into_owned();
    }
    body = HEADING_OPEN
        .replace_all(&body, |caps: &regex::Captures| {
            let level = caps[1].parse::<usize>().unwrap_or(1).min(6);
            format!("\n\n{} ", "#".repeat(level))
        })
        .into_owned();
    body = HEADING_CLOSE.replace_all(&body, "\n\n").into_owned();
    body = BR_RE.replace_all(&body, "\n").into_owned();
    body = LI_OPEN.replace_all(&body, "\n- ").into_owned();
    body = BLOCK_CLOSE.replace_all(&body, "\n").into_owned();
    body = ANY_TAG.replace_all(&body, "").into_owned();
    body = decode_entities(&body);
    let lines: Vec<String> = body
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    let joined = MULTI_BLANK
        .replace_all(&lines.join("\n"), "\n\n")
        .into_owned();
    HtmlDoc {
        title,
        description,
        canonical,
        markdown: joined.trim().to_string(),
    }
}

pub fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') || href.starts_with("mailto:") {
        return String::new();
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.split('#').next().unwrap_or(href).to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return href.to_string();
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if href.starts_with("//") {
        return format!("{scheme}:{href}");
    }
    if href.starts_with('/') {
        return format!("{scheme}://{host}{href}");
    }
    let base_path = format!("/{path}");
    let dir = match base_path.rfind('/') {
        Some(idx) => &base_path[..=idx],
        None => "/",
    };
    format!("{scheme}://{host}{dir}{href}")
}

pub fn escape_md_cell(value: &str) -> String {
    value
        .replace('|', "\\|")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_string()
}

pub fn rows_to_markdown_table(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push_str("| ");
    out.push_str(
        &headers
            .iter()
            .map(|h| escape_md_cell(h))
            .collect::<Vec<_>>()
            .join(" | "),
    );
    out.push_str(" |\n| ");
    out.push_str(
        &headers
            .iter()
            .map(|_| "---".to_string())
            .collect::<Vec<_>>()
            .join(" | "),
    );
    out.push_str(" |\n");
    for row in rows {
        out.push_str("| ");
        let cells: Vec<String> = (0..headers.len())
            .map(|i| escape_md_cell(row.get(i).map(String::as_str).unwrap_or("")))
            .collect();
        out.push_str(&cells.join(" | "));
        out.push_str(" |\n");
    }
    out
}

fn objects_to_tables(items: &[Value]) -> String {
    let mut headers: Vec<String> = Vec::new();
    for item in items {
        if let Some(obj) = item.as_object() {
            for key in obj.keys() {
                if !headers.contains(key) {
                    headers.push(key.clone());
                }
            }
        }
    }
    if headers.is_empty() {
        return items
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n");
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let obj = item.as_object();
            headers
                .iter()
                .map(|h| {
                    obj.and_then(|o| o.get(h))
                        .map(|v| match v {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    rows_to_markdown_table(&headers, &rows)
}

pub fn json_to_text(raw: &str) -> Result<String, serde_json::Error> {
    let value: Value = serde_json::from_str(raw)?;
    Ok(match &value {
        Value::Array(items) => {
            if items.is_empty() {
                "[]".to_string()
            } else {
                items
                    .chunks(100)
                    .map(objects_to_tables)
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
        }
        Value::Object(map) => {
            let mut parts = Vec::new();
            for (key, val) in map {
                match val {
                    Value::Array(items)
                        if !items.is_empty() && items.iter().all(|i| i.is_object()) =>
                    {
                        parts.push(format!("## {key}\n\n{}", objects_to_tables(items)));
                    }
                    Value::String(s) => parts.push(format!("- {key}: {s}")),
                    other => parts.push(format!("- {key}: {other}")),
                }
            }
            parts.join("\n")
        }
        other => other.to_string(),
    })
}

pub fn parse_csv_records(raw: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => {
                    if chars.peek() == Some(&'"') {
                        chars.next();
                        field.push('"');
                    } else {
                        in_quotes = false;
                    }
                }
                c => field.push(c),
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            ',' => {
                row.push(std::mem::take(&mut field));
            }
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                if !(row.len() == 1 && row[0].is_empty()) {
                    records.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            c => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        records.push(row);
    }
    records
}

pub fn csv_to_markdown(raw: &str) -> String {
    let records = parse_csv_records(raw);
    if records.is_empty() {
        return String::new();
    }
    let headers = &records[0];
    let rows: Vec<Vec<String>> = records[1..]
        .iter()
        .map(|r| {
            let mut out = r.clone();
            while out.len() < headers.len() {
                out.push(String::new());
            }
            out.truncate(headers.len());
            out
        })
        .collect();
    rows_to_markdown_table(headers, &rows)
}

pub fn convert_file_content(path: &str, bytes: &[u8]) -> Option<String> {
    let lower = path.to_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        let html = String::from_utf8_lossy(bytes);
        let doc = extract_html(&html, "");
        return Some(doc.markdown);
    }
    if lower.ends_with(".json") {
        let text = String::from_utf8_lossy(bytes);
        return json_to_text(&text).ok();
    }
    if lower.ends_with(".csv") {
        let text = String::from_utf8_lossy(bytes);
        return Some(csv_to_markdown(&text));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_html_strips_chrome_and_keeps_text() {
        let html = r#"<html><head><title>My Page</title>
        <meta name="description" content="A test page">
        <link rel="canonical" href="/canonical"></head>
        <body><nav>menu here</nav><script>alert(1)</script>
        <h1>Hello &amp; Welcome</h1><p>First paragraph.</p>
        <footer>footer junk</footer><style>.x{}</style></body></html>"#;
        let doc = extract_html(html, "https://example.com/a/b");
        assert_eq!(doc.title, "My Page");
        assert_eq!(doc.description, "A test page");
        assert_eq!(
            doc.canonical.as_deref(),
            Some("https://example.com/canonical")
        );
        assert!(doc.markdown.contains("# Hello & Welcome"));
        assert!(doc.markdown.contains("First paragraph."));
        assert!(!doc.markdown.contains("menu here"));
        assert!(!doc.markdown.contains("alert"));
        assert!(!doc.markdown.contains("footer junk"));
        assert!(!doc.markdown.contains(".x{}"));
    }

    #[test]
    fn resolve_url_handles_relative_and_absolute() {
        assert_eq!(
            resolve_url("https://example.com/docs/a", "b.html"),
            "https://example.com/docs/b.html"
        );
        assert_eq!(
            resolve_url("https://example.com/docs/a", "/root"),
            "https://example.com/root"
        );
        assert_eq!(
            resolve_url("https://example.com", "https://other.com/x#frag"),
            "https://other.com/x"
        );
    }

    #[test]
    fn json_to_text_converts_array_of_objects_to_table() {
        let raw = r#"[{"name":"alice","age":30},{"name":"bob","age":25,"city":"seoul"}]"#;
        let text = json_to_text(raw).unwrap();
        assert!(
            text.contains("| name |") || text.contains("| name "),
            "got: {text}"
        );
        assert!(text.contains("age") && text.contains("city"), "got: {text}");
        assert!(text.contains("alice") && text.contains("30"), "got: {text}");
        assert!(
            text.contains("bob") && text.contains("25") && text.contains("seoul"),
            "got: {text}"
        );
    }

    #[test]
    fn csv_to_markdown_handles_quotes_and_commas() {
        let raw = "name,note\n\"Alice, A\",\"line1\nline2\"\nBob,plain\n";
        let text = csv_to_markdown(raw);
        assert!(text.contains("| name | note |"));
        assert!(text.contains("| Alice, A | line1 line2 |"));
        assert!(text.contains("| Bob | plain |"));
    }

    #[test]
    fn convert_file_content_dispatches_by_extension() {
        let html = convert_file_content("x.html", b"<p>hi</p>").unwrap();
        assert!(html.contains("hi"));
        let json = convert_file_content("x.json", br#"[{"a":1}]"#).unwrap();
        assert!(json.contains("| a |"));
        let csv = convert_file_content("x.csv", b"a,b\n1,2\n").unwrap();
        assert!(csv.contains("| 1 | 2 |"));
        assert!(convert_file_content("x.md", b"raw").is_none());
    }

    #[test]
    fn decode_entities_handles_named_and_numeric() {
        assert_eq!(decode_entities("a &amp; b &#65; &#x42;"), "a & b A B");
    }
}
