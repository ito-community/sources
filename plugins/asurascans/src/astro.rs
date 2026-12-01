//! Data the site's pages carry in Astro islands.
//!
//! Every interactive component of a page is an `<astro-island>` element whose `props` attribute is
//! the component's data as JSON, HTML-escaped, with each value serialised as a `[tag, value]`
//! pair: tag 0 wraps a plain value or an object whose fields are pairs again, tag 1 wraps an array
//! of pairs, and a bare `[0]` is an undefined value. The home page, the series page and the
//! reader all hand their lists to the page this way, so reading the attribute directly gives the
//! whole list in one step and needs no HTML parsing.

use serde_json::Value;

use crate::text::decode_entities;

/// The decoded props of every island of `component` in `html`, in page order. An island whose
/// props are not valid JSON is skipped.
pub fn props(html: &str, component: &str) -> Vec<Value> {
    encoded_props(html, component).iter().map(decode).collect()
}

/// Encoded props for parsers that preserve the site's original chapter-row representation.
pub fn encoded_props(html: &str, component: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for (start, _) in html.match_indices("<astro-island") {
        let after = &html[start + "<astro-island".len()..];
        if !after.starts_with(char::is_whitespace) {
            continue;
        }
        // Attribute values are escaped, so the first `>` ends the opening tag.
        let Some(end) = after.find('>') else { continue };
        let tag = &after[..end];
        if component_of(tag).as_deref() != Some(component) {
            continue;
        }
        let Some(raw) = attribute(tag, "props") else {
            continue;
        };
        if let Ok(value) = serde_json::from_str::<Value>(&decode_entities(raw)) {
            found.push(value);
        }
    }
    found
}

/// The island's component name: the file stem of its `component-url`, which looks like
/// `/_astro/ChapterListReact.BwPO5y7S.js`.
fn component_of(tag: &str) -> Option<String> {
    let url = attribute(tag, "component-url")?;
    let file = url.rsplit('/').next()?;
    let name = file.split('.').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// The raw (still escaped) value of a double-quoted attribute of an opening tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut search = 0;
    while let Some(found) = tag[search..].find(name) {
        let at = search + found;
        search = at + name.len();
        let preceded = tag[..at].ends_with(char::is_whitespace);
        let Some(value) = tag[search..].strip_prefix("=\"") else {
            continue;
        };
        if preceded {
            return value.split_once('"').map(|(value, _)| value);
        }
    }
    None
}

/// Turns Astro's `[tag, value]` serialisation back into the plain JSON it stands for.
pub fn decode(value: &Value) -> Value {
    match value {
        Value::Array(pair) => match (pair.first().and_then(Value::as_i64), pair.get(1)) {
            (Some(0), Some(inner)) => decode_plain(inner),
            (Some(0), None) => Value::Null,
            (Some(1), Some(Value::Array(items))) => {
                Value::Array(items.iter().map(decode).collect())
            }
            // Other tags (dates, sets, maps, ...) are not used by the lists this plugin reads.
            _ => value.clone(),
        },
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, field)| (name.clone(), decode(field)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The payload of a tag-0 pair: a primitive as is, an object with its fields decoded.
fn decode_plain(value: &Value) -> Value {
    match value {
        Value::Object(_) => decode(value),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn pairs_decode_to_plain_json() {
        let encoded = json!({
            "title": [0, "Overgeared"],
            "rating": [0, 9.5],
            "missing": [0],
            "tags": [1, [[0, "a"], [0, "b"]]],
            "row": [0, {"n": [0, 1], "inner": [1, [[0, {"x": [0, true]}]]]}],
            "empty": [1, []],
        });
        assert_eq!(
            decode(&encoded),
            json!({
                "title": "Overgeared",
                "rating": 9.5,
                "missing": null,
                "tags": ["a", "b"],
                "row": {"n": 1, "inner": [{"x": true}]},
                "empty": [],
            })
        );
    }

    #[test]
    fn islands_are_found_by_component_and_their_props_unescaped() {
        let html = concat!(
            r#"<div><astro-island uid="a" component-url="/_astro/SearchBar.BXy6.js" props="{}" ssr></astro-island>"#,
            r#"<astro-island uid="b" component-url="/_astro/ChapterListReact.BwPO5y7S.js" "#,
            r#"component-export="default" props="{&quot;chapters&quot;:[1,[[0,{&quot;number&quot;:[0,6],&quot;title&quot;:[0,&quot;Tom &amp; Jerry&quot;]}]]]}" ssr client="load">"#,
            r#"</astro-island><p props="not an island"></p>"#,
            r#"<astro-island uid="c" component-url="/_astro/ChapterListReact.BwPO5y7S.js" props="{broken" ssr>"#,
            r#"</astro-island></div>"#,
        );
        let found = props(html, "ChapterListReact");
        assert_eq!(found.len(), 1, "the island with broken JSON is skipped");
        assert_eq!(
            found[0],
            json!({"chapters": [{"number": 6, "title": "Tom & Jerry"}]})
        );
        assert!(props(html, "ChapterList").is_empty(), "names match whole");
        assert_eq!(props(html, "SearchBar"), vec![json!({})]);
    }

    #[test]
    fn a_prop_named_like_another_attribute_is_not_confused_with_it() {
        let html = r#"<astro-island data-props="x" component-url="/_astro/Reader.js" props="{&quot;a&quot;:[0,1]}">"#;
        assert_eq!(props(html, "Reader"), vec![json!({"a": 1})]);
    }

    /// The reader island of a locked chapter, as saved from the site: its page list is an empty
    /// array and it says it is locked.
    #[test]
    fn a_real_island_decodes() {
        let html = include_str!("fixtures/reader_locked.html");
        let found = props(html, "ChapterReader");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["isLocked"], json!(true));
        assert_eq!(found[0]["pages"], json!([]));
        assert_eq!(found[0]["chapterTitle"], Value::Null);
    }
}
