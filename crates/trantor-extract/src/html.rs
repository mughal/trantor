//! HTML: visible text only. Scripts and styles are dropped, never run.

use crate::{DocSummary, Parsed, Section};

pub(crate) fn parse(bytes: &[u8]) -> Parsed {
    let src = crate::text::decode(bytes);
    let (text, title) = strip(&src);
    Parsed {
        sections: vec![Section {
            text,
            ..Section::default()
        }],
        summary: DocSummary {
            title,
            ..DocSummary::default()
        },
        warnings: Vec::new(),
    }
}

const BLOCK_TAGS: &[&str] = &[
    "p",
    "br",
    "div",
    "li",
    "tr",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "table",
    "section",
    "article",
    "pre",
    "blockquote",
    "td",
    "th",
];

fn strip(src: &str) -> (String, Option<String>) {
    let mut out = String::with_capacity(src.len() / 2);
    let mut title = None;
    let lower = src.to_ascii_lowercase();
    let mut i = 0;
    let b = src.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            if lower[i..].starts_with("<!--") {
                i = lower[i..].find("-->").map_or(b.len(), |e| i + e + 3);
                continue;
            }
            let end = lower[i..].find('>').map_or(b.len(), |e| i + e + 1);
            let tag = &lower[i + 1..end.saturating_sub(1).max(i + 1)];
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !tag.starts_with('/') && (name == "script" || name == "style" || name == "title") {
                let close = format!("</{name}");
                let body_end = lower[end..].find(&close).map_or(b.len(), |e| end + e);
                if name == "title" {
                    let t = decode_entities(src[end..body_end].trim());
                    if !t.is_empty() {
                        title = Some(t);
                    }
                }
                i = lower[body_end..]
                    .find('>')
                    .map_or(b.len(), |e| body_end + e + 1);
                continue;
            }
            if BLOCK_TAGS.contains(&name.as_str()) {
                out.push('\n');
            } else {
                out.push(' ');
            }
            i = end;
        } else {
            let next = src[i..].find('<').map_or(b.len(), |n| i + n);
            out.push_str(&decode_entities(&src[i..next]));
            i = next;
        }
    }
    // Collapse runs of blank space while keeping line breaks.
    let text = out
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (text, title)
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => ent
                .strip_prefix("#x")
                .or_else(|| ent.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        if let Some(c) = ch {
            out.push(c);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_visible_text_only() {
        let html = "<html><head><title>Q3 &amp; plan</title><style>p{x:1}</style>\
                    <script>alert('x')</script></head><body><h1>Budget</h1>\
                    <p>Total&nbsp;is &#36;5 &lt;draft&gt;</p><!-- hidden --></body></html>";
        let (text, title) = strip(html);
        assert_eq!(title.as_deref(), Some("Q3 & plan"));
        assert_eq!(text, "Budget\nTotal is $5 <draft>");
    }
}
