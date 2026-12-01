//! Scraping helpers shared by the parsers.

use scraper::{ElementRef, Selector};

/// Compiles a CSS selector. Every selector in this crate is a constant, so a parse failure is a bug.
pub fn selector(css: &str) -> Selector {
    Selector::parse(css).expect("selectors in this crate are valid constants")
}

/// Visible text of an element with whitespace collapsed.
pub fn text(element: ElementRef<'_>) -> String {
    let raw: String = element.text().collect();
    collapse(&raw)
}

/// Collapses every run of whitespace, including non-breaking spaces, to one space.
pub fn collapse(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Attribute value by name.
pub fn attr<'a>(element: ElementRef<'a>, name: &str) -> Option<&'a str> {
    element.value().attr(name)
}

/// The first descendant matching `css`.
pub fn first<'a>(scope: ElementRef<'a>, css: &str) -> Option<ElementRef<'a>> {
    scope.select(&selector(css)).next()
}

/// Text of the first descendant matching `css` that has non-empty text.
pub fn first_text(scope: ElementRef<'_>, css: &str) -> Option<String> {
    let matcher = selector(css);
    scope.select(&matcher).find_map(|el| non_empty(text(el)))
}

/// A non-empty, trimmed copy of the attribute of the first descendant matching `css`.
pub fn first_attr(scope: ElementRef<'_>, css: &str, name: &str) -> Option<String> {
    let matcher = selector(css);
    scope
        .select(&matcher)
        .find_map(|el| attr(el, name).map(str::trim).filter(|v| !v.is_empty()))
        .map(str::to_owned)
}

/// `Some` only for non-empty strings.
pub fn non_empty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

/// The first number in `raw`, such as `7.49` in ` 7.49 ` or `12` in `12 eps`.
pub fn leading_number(raw: &str) -> Option<f64> {
    let start = raw.find(|c: char| c.is_ascii_digit())?;
    let rest = &raw[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    rest[..end].trim_end_matches('.').parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use scraper::Html;

    #[test]
    fn text_collapses_whitespace() {
        let root = Html::parse_fragment("<p>  one\n   two <b>three</b>\u{a0}</p>");
        let p = root
            .select(&selector("p"))
            .next()
            .expect("paragraph present");
        assert_eq!(text(p), "one two three");
    }

    #[test]
    fn leading_number_reads_the_first_figure() {
        assert_eq!(leading_number(" 7.49 "), Some(7.49));
        assert_eq!(leading_number("12 eps"), Some(12.0));
        assert_eq!(leading_number("Ep 3."), Some(3.0));
        assert_eq!(leading_number("?"), None);
        assert_eq!(leading_number(""), None);
    }
}
