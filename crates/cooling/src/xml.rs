//! Just enough XML to read Task Scheduler's listing.

/// Calls `visit` with the path of every element that has text directly inside and that text, its entities replaced.
/// Returns false when the document isn't well formed.
pub(crate) fn texts(document: &str, mut visit: impl FnMut(&[&str], &str)) -> bool {
    let mut path: Vec<&str> = Vec::new();
    let mut text = String::new();
    let mut rest = document;
    loop {
        let Some((before, after)) = rest.split_once('<') else { return path.is_empty() };
        text.push_str(&unescape(before));
        let skipped = [("!--", "-->"), ("![CDATA[", "]]>"), ("?", "?>"), ("!", ">")].iter().find(|(open, _)| after.starts_with(open));
        if let Some((open, close)) = skipped {
            let Some((inside, next)) = after[open.len()..].split_once(close) else { return false };
            if *open == "![CDATA[" {
                text.push_str(inside);
            }
            rest = next;
            continue;
        }
        let Some(end) = tag_end(after) else { return false };
        let tag = &after[..end];
        rest = &after[end + 1..];
        let name = tag.trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or_default();
        if tag.starts_with('/') {
            if path.last() != Some(&name) {
                return false;
            }
            if !text.is_empty() {
                visit(&path, &text);
            }
            path.pop();
        } else if !tag.ends_with('/') {
            path.push(name);
        }
        text.clear();
    }
}

/// Where a tag ends; a `>` inside a quoted attribute doesn't count.
fn tag_end(tag: &str) -> Option<usize> {
    let mut quote = None;
    tag.char_indices().find_map(|(at, c)| {
        match (quote, c) {
            (None, '>') => return Some(at),
            (None, '"' | '\'') => quote = Some(c),
            (Some(open), c) if open == c => quote = None,
            _ => {}
        }
        None
    })
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        let found = after.split_once(';').and_then(|(name, next)| Some((entity(name)?, next)));
        let (c, next) = found.unwrap_or(('&', after));
        out.push(c);
        rest = next;
    }
    out + rest
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = number.strip_prefix('x').map_or_else(|| number.parse(), |hex| u32::from_str_radix(hex, 16));
            char::from_u32(code.ok()?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(document: &str) -> Option<Vec<String>> {
        let mut found = Vec::new();
        texts(document, |path, text| found.push(format!("{}={text}", path.join("/")))).then_some(found)
    }

    #[test]
    fn texts_come_with_their_path_and_entities() {
        let document = r#"<?xml version="1.0"?><!DOCTYPE a><a x="1>2"><b>one &amp; &#x41;&#66; &odd;</b><c/><!-- <d>no</d> --><b><![CDATA[<raw>]]></b></a>"#;
        assert_eq!(read(document).unwrap(), ["a/b=one & AB &odd;", "a/b=<raw>"]);
    }

    #[test]
    fn broken_documents_are_refused() {
        for document in ["<a><b></a>", "<a>", "<a", "<a><!-- </a>", "</a>"] {
            assert!(read(document).is_none(), "{document}");
        }
    }
}
