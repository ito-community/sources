//! Chapter pages: comic images from the CDN and novel paragraphs from the reader.

use ito_rs::models::{Chapter, ContentKind, Page, PageContent};
use ito_rs::{Error, Result};
use scraper::Html;

use crate::http;
use crate::util::{attr, malformed, selector, text};

/// Notice the reader shows in place of pages for a chapter it will not open.
const LOCKED_NOTICE: &str = "This Chapter is locked";

/// Pages of a chapter, read in the kind the chapter was listed with.
pub fn pages(chapter: &Chapter) -> Result<Vec<Page>> {
    let url = chapter.url.as_deref().ok_or_else(malformed)?;
    let path = chapter_path(url)?;
    let document = Html::parse_document(&http::get(path)?);
    let contents = match chapter.kind {
        ContentKind::Images => image_urls(&document)?,
        ContentKind::Text => paragraphs(&document),
    };
    if contents.is_empty() {
        return Err(if locked(&document) {
            locked_error()
        } else {
            malformed()
        });
    }
    Ok(contents
        .into_iter()
        .enumerate()
        .map(|(index, content)| page_at(index, content))
        .collect())
}

/// The request path of a chapter URL on the site. The chapter row supplies the URL; it is never built here.
fn chapter_path(url: &str) -> Result<&str> {
    url.strip_prefix(http::ORIGIN)
        .filter(|path| path.starts_with('/'))
        .ok_or_else(malformed)
}

/// Image pages from the reader. Each image must come from the CDN; anything else is a site change.
fn image_urls(document: &Html) -> Result<Vec<PageContent>> {
    document
        .select(&selector("#reader-wrap img.reader-page"))
        .map(|img| {
            let src = attr(img, "src")
                .map(str::trim)
                .filter(|src| !src.is_empty())
                .ok_or_else(malformed)?;
            if !is_cdn_url(src) {
                return Err(malformed());
            }
            Ok(PageContent::Url(src.to_owned()))
        })
        .collect()
}

fn is_cdn_url(url: &str) -> bool {
    url.strip_prefix(http::CDN_ORIGIN)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// One text page per non-empty paragraph of a novel chapter.
fn paragraphs(document: &Html) -> Vec<PageContent> {
    document
        .select(&selector("#reader-wrap .prose-note p"))
        .map(text)
        .filter(|paragraph| !paragraph.is_empty())
        .map(PageContent::Text)
        .collect()
}

fn locked(document: &Html) -> bool {
    text(document.root_element()).contains(LOCKED_NOTICE)
}

fn locked_error() -> Error {
    Error::NeedsLogin(
        "This chapter is locked on Siren Scans. Unlock it on the website, then try again."
            .to_owned(),
    )
}

fn page_at(index: usize, content: PageContent) -> Page {
    Page {
        index: i32::try_from(index).unwrap_or(i32::MAX),
        content,
        has_description: false,
        description: None,
        headers: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(html: &str) -> Html {
        Html::parse_document(html)
    }

    fn image_text(content: PageContent) -> String {
        match content {
            PageContent::Url(url) => url,
            PageContent::Text(text) => text,
            other => panic!("unexpected page content {other:?}"),
        }
    }

    #[test]
    fn chapter_path_requires_site_origin() {
        assert_eq!(
            chapter_path("https://sirenscans.net/slug-chapter-1").ok(),
            Some("/slug-chapter-1")
        );
        assert!(chapter_path("https://sirenscans.net.example.com/slug").is_err());
        assert!(chapter_path("https://other.example/slug").is_err());
    }

    #[test]
    fn image_pages_come_from_reader_in_order() {
        let html = r#"<div id="reader-wrap">
            <img class="reader-page" data-page="1" src="https://cdn.meowing.org/uploads/a.avif">
            <img class="reader-page" data-page="2" src="https://cdn.meowing.org/uploads/b">
        </div>"#;
        let urls: Vec<String> = image_urls(&document(html))
            .unwrap()
            .into_iter()
            .map(image_text)
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://cdn.meowing.org/uploads/a.avif",
                "https://cdn.meowing.org/uploads/b",
            ]
        );
    }

    #[test]
    fn image_pages_reject_foreign_hosts() {
        let html = r#"<div id="reader-wrap">
            <img class="reader-page" src="https://cdn.meowing.org.example.com/a.avif">
        </div>"#;
        assert!(image_urls(&document(html)).is_err());
    }

    #[test]
    fn novel_paragraphs_drop_empty_and_markup() {
        let html = r#"<div id="reader-wrap" class="rd-novel">
            <div class="reader-page reader-note"><div class="prose-note">
                <p>First <em>line</em>.</p><p>   </p><p>Second line.</p>
            </div></div>
        </div>"#;
        let texts: Vec<String> = paragraphs(&document(html))
            .into_iter()
            .map(image_text)
            .collect();
        assert_eq!(texts, vec!["First line.", "Second line."]);
    }

    #[test]
    fn locked_chapter_is_detected() {
        let html = r#"<div id="reader-wrap"><p>This Chapter is locked</p></div>"#;
        assert!(locked(&document(html)));
        assert!(matches!(locked_error(), Error::NeedsLogin(_)));
    }
}
