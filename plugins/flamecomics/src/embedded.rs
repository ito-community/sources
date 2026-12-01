//! Extract the site's embedded Next.js JSON without constructing a DOM for the entire page.

use serde_json::Value;

use crate::{Result, malformed};

/// Decode the raw text of the script whose exact id is `__NEXT_DATA__`.
pub fn document(html: &str) -> Result<Value> {
    serde_json::from_str(script_text(html).ok_or_else(malformed)?).map_err(|_| malformed())
}

/// Find a markup tag's end without mistaking a quoted attribute's `>` for it.
fn tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    for (i, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), close) if open == close => quote = None,
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'>') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The first id attribute, using HTML's quoted/unquoted attribute boundaries. No strings are
/// allocated, and a lookalike such as `data-id` or text inside another attribute does not match.
fn script_id(mut attributes: &str) -> Option<&str> {
    loop {
        attributes = attributes.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if attributes.is_empty() {
            return None;
        }
        let end = attributes
            .find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '/')
            .unwrap_or(attributes.len());
        let name = &attributes[..end];
        attributes = attributes[end..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if !attributes.starts_with('=') {
            if name.eq_ignore_ascii_case("id") {
                return None;
            }
            continue;
        }
        attributes = attributes[1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let (value, remaining) = match attributes.as_bytes().first()? {
            b'\'' | b'"' => {
                let quote = attributes.as_bytes()[0] as char;
                let after_quote = &attributes[1..];
                let end = after_quote.find(quote)?;
                (&after_quote[..end], &after_quote[end + 1..])
            }
            _ => {
                let end = attributes
                    .find(|c: char| c.is_ascii_whitespace())
                    .unwrap_or(attributes.len());
                (&attributes[..end], &attributes[end..])
            }
        };
        if name.eq_ignore_ascii_case("id") {
            return Some(value);
        }
        attributes = remaining;
    }
}

/// Locate a raw-text element's real closing tag, not a prefix such as `</scripture>`.
fn raw_end<'a>(mut text: &'a str, name: &str) -> Option<(&'a str, &'a str)> {
    let original = text;
    let mut offset = 0;
    while let Some(start) = text.find('<') {
        offset += start;
        text = &text[start..];
        if let Some(after_slash) = text.strip_prefix("</")
            && after_slash
                .get(..name.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
            && after_slash
                .as_bytes()
                .get(name.len())
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
        {
            let end = tag_end(after_slash)?;
            return Some((&original[..offset], &after_slash[end + 1..]));
        }
        text = &text[1..];
        offset += 1;
    }
    None
}

fn script_text(mut html: &str) -> Option<&str> {
    while let Some(start) = html.find('<') {
        html = &html[start + 1..];
        if let Some(comment) = html.strip_prefix("!--") {
            html = &comment[comment.find("-->")? + 3..];
            continue;
        }
        let end = tag_end(html)?;
        let opening = &html[..end];
        html = &html[end + 1..];
        let name_end = opening
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != ':')
            .unwrap_or(opening.len());
        let name = &opening[..name_end];
        // Script text, CSS, and RCDATA can contain tag-looking text that isn't an HTML element.
        if ["script", "style", "textarea", "title"]
            .iter()
            .any(|raw| name.eq_ignore_ascii_case(raw))
        {
            let (body, remaining) = raw_end(html, name)?;
            if name.eq_ignore_ascii_case("script")
                && script_id(&opening[name_end..]) == Some("__NEXT_DATA__")
            {
                return Some(body);
            }
            html = remaining;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn observed_next_data_tag_decodes_the_document() {
        let html = r#"<!DOCTYPE html><html><head><script src="/_next/static/chunks/app.js" defer=""></script></head><body><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"series":[]}},"buildId":"SJUAxRSeSixZEj5unG9ue"}</script></body></html>"#;
        let data = document(html).expect("Next.js JSON");
        assert_eq!(data.pointer("/props/pageProps/series"), Some(&json!([])));
        assert_eq!(data["buildId"], "SJUAxRSeSixZEj5unG9ue");
    }

    #[test]
    fn attributes_can_change_order_quotes_spacing_and_tag_case() {
        for opening in [
            r#"<script type='application/json' nonce="a>b" id = '__NEXT_DATA__'>"#,
            "<SCRIPT defer TYPE=application/json ID=__NEXT_DATA__ >",
            "<script\nnonce='a<b'\tid\t=\t\"__NEXT_DATA__\"\n>",
        ] {
            assert_eq!(
                document(&format!("{opening}{{\"ok\":true}}</ScRiPt >")).expect("script"),
                json!({"ok":true})
            );
        }
    }

    #[test]
    fn ignores_comments_non_target_scripts_and_attribute_lookalikes() {
        let html = r#"
            <!-- <script id="__NEXT_DATA__">{"wrong":"comment"}</script> -->
            <div data-text='<script id="__NEXT_DATA__">'>not a script</div>
            <script data-id="__NEXT_DATA__">{"wrong":"attribute"}</script>
            <script id="__NEXT_DATA__suffix">{"wrong":"prefix"}</script>
            <script>const example = '<script id="__NEXT_DATA__">';</script>
            <style>.example::after {content:'<script id="__NEXT_DATA__">'}</style>
            <textarea><script id="__NEXT_DATA__">not an element</script></textarea>
            <script nonce="id='__NEXT_DATA__'">{"wrong":"quoted text"}</script>
            <scripture id="__NEXT_DATA__">not a script</scripture>
            <script id="__NEXT_DATA__">{"right":"title & raw text"}</script>
        "#;
        assert_eq!(
            document(html).expect("real script"),
            json!({"right":"title & raw text"})
        );
    }

    #[test]
    fn raw_script_text_is_not_html_entity_decoded_or_prefix_closed() {
        let html = r#"<script id="__NEXT_DATA__">{"text":"&amp; </scripture> 한글"}</script>"#;
        assert_eq!(
            document(html).expect("raw JSON")["text"],
            "&amp; </scripture> 한글"
        );
    }

    #[test]
    fn missing_truncated_and_invalid_payloads_fail_closed() {
        for html in [
            "",
            "<script id='other'>{}</script>",
            "<script id='__NEXT_DATA__'",
            "<script id='__NEXT_DATA__'>{}",
            "<script id='__NEXT_DATA__'>invalid</script>",
            "<!-- <script id='__NEXT_DATA__'>{}</script>",
            "<script id='__NEXT_DATA__' id='other'>not JSON</script><script id='__NEXT_DATA__'>{}</script>",
        ] {
            assert!(document(html).is_err(), "must reject {html:?}");
        }
    }
}
