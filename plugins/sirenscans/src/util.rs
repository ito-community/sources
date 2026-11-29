//! Scraping helpers shared by the parsers.

use ito_rs::Error;
use scraper::{ElementRef, Selector};

/// Error for a page whose markup no longer matches what the plugin expects.
pub fn malformed() -> Error {
    Error::Server("Siren Scans returned an unexpected page layout".into())
}

/// Compiles a CSS selector. Every selector in this crate is a constant, so a parse failure is a bug.
pub fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("selectors in this crate are valid constants")
}

/// Visible text of an element with whitespace collapsed.
pub fn text(element: ElementRef<'_>) -> String {
    let raw: String = element.text().collect();
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Attribute value by name.
pub fn attr<'a>(element: ElementRef<'a>, name: &str) -> Option<&'a str> {
    element.value().attr(name)
}

/// Text of the first descendant matching `css` that has non-empty text.
pub fn first_text(scope: ElementRef<'_>, css: &str) -> Option<String> {
    let matcher = selector(css);
    scope.select(&matcher).find_map(|el| non_empty(text(el)))
}

/// `Some` only for non-empty strings.
pub fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}
#[cfg(test)]
mod tests {
    use super::*;
    use scraper::Html;

    #[test]
    fn text_collapses_whitespace() {
        let root = Html::parse_fragment("<p>  one\n   two <b>three</b> </p>");
        let p = root
            .select(&selector("p"))
            .next()
            .expect("paragraph present");
        assert_eq!(text(p), "one two three");
    }
}
