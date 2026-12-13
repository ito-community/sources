//! Asura Scans comics, with the site's featured carousel, filtered catalog and paid chapter flags.
use ito_rs::controls::{SearchCapabilities, SearchSuggestion, SettingsForm};
use ito_rs::models::manga::{Chapter, Manga, PageResult};
use ito_rs::models::{FilterItem, HomeLayout, LinkValue, Listing, Page, PageContent};
use ito_rs::net::Request;
use ito_rs::provider::MangaProvider;
use ito_rs::{Error, Result};
use serde_json::Value;

mod astro;
mod chapters;
mod helpers;
mod home;
mod search;
mod series;
mod settings;
mod text;
mod time;

struct AsuraScans;

fn chapter_list_missing() -> Error {
    Error::Host("Asura Scans returned a series page without its chapter list".into())
}

fn pages_missing() -> Error {
    Error::Host("Asura Scans returned a chapter page without its page list".into())
}

fn locked_error() -> Error {
    Error::NeedsLogin(
        "This chapter is locked on Asura Scans. Open it in the browser to sign in or unlock it."
            .into(),
    )
}

/// A reader's explicit locked state takes precedence over a possibly stale saved chapter flag.
fn reader_pages(props: &Value, chapter: &Chapter) -> Result<Vec<Page>> {
    if props["isLocked"].as_bool() == Some(true) {
        return Err(locked_error());
    }
    let Some(rows) = props["pages"].as_array().filter(|rows| !rows.is_empty()) else {
        return Err(
            if props["isLocked"].as_bool().is_none() && chapter.paywalled == Some(true) {
                locked_error()
            } else {
                pages_missing()
            },
        );
    };
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let url = row["url"]
                .as_str()
                .filter(|url| !url.is_empty())
                .ok_or_else(|| {
                    Error::Host(
                        "Asura Scans returned a chapter page without an image address".into(),
                    )
                })?;
            Ok(Page {
                index: index as i32,
                content: PageContent::Url(url.into()),
                has_description: false,
                description: None,
                headers: None,
            })
        })
        .collect()
}

fn placeholder(key: String, url: String) -> Manga {
    use ito_rs::models::manga::{ContentRating, Status, Viewer};
    Manga {
        key,
        title: String::new(),
        authors: None,
        artist: None,
        description: None,
        tags: None,
        cover: None,
        url: Some(url),
        status: Status::Unknown,
        content_rating: ContentRating::Safe,
        nsfw: 0,
        viewer: Viewer::Webtoon,
        chapters: None,
        catalog: None,
    }
}

impl MangaProvider for AsuraScans {
    fn get_settings_form() -> Result<SettingsForm> {
        Ok(settings::form())
    }
    fn get_search_capabilities() -> Result<SearchCapabilities> {
        Ok(search::capabilities())
    }
    fn get_search_suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
        search::suggestions(query)
    }
    fn get_home() -> Result<HomeLayout> {
        home::home()
    }
    fn get_manga_list(listing: Listing, page: i32) -> Result<PageResult> {
        search::listing(&listing.id, page)
    }
    fn get_search_manga_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        search::search(query, page, &filters)
    }
    fn handle_url(url: &str) -> Result<LinkValue> {
        let key = helpers::get_manga_key(url)
            .ok_or_else(|| Error::Host("Invalid Asura Scans URL".into()))?;
        Ok(LinkValue::Manga(placeholder(key, url.into())))
    }

    fn get_manga_update(
        mut manga: Manga,
        needs_details: bool,
        needs_chapters: bool,
    ) -> Result<Manga> {
        if !needs_details && !needs_chapters {
            return Ok(manga);
        }
        let mut requests = Vec::new();
        if needs_details {
            requests.push(helpers::api_request(&format!(
                "/series/{}",
                search::encode(&manga.key)
            )));
        }
        if needs_chapters {
            requests.push(helpers::page_request(&helpers::get_manga_url(&manga.key)));
        }
        // Details and chapters are independent; send them together when both are requested.
        let mut responses = Request::send_all(&requests).into_iter();
        if needs_details {
            let response = responses.next().ok_or_else(|| {
                Error::Host("Asura Scans series detail: missing batch response".into())
            })??;
            helpers::check_response(response.status, &response.body)?;
            let old_chapters = manga.chapters.take();
            let old_catalog = manga.catalog.take();
            let detail = series::detail(&response.body)?;
            if detail.slug != manga.key {
                return Err(Error::Host(
                    "Asura Scans series detail: returned slug does not match the requested series"
                        .into(),
                ));
            }
            manga = detail.into_manga();
            manga.chapters = old_chapters;
            manga.catalog = old_catalog;
        }
        if needs_chapters {
            let response = responses.next().ok_or_else(chapter_list_missing)??;
            helpers::check_response(response.status, &response.body)?;
            let html = std::str::from_utf8(&response.body).map_err(|_| chapter_list_missing())?;
            let props = astro::encoded_props(html, "ChapterListReact");
            let rows = props
                .first()
                .and_then(|props| props["chapters"][1].as_array())
                .ok_or_else(chapter_list_missing)?;
            let show_locked = settings::show_locked()?;
            manga.chapters = Some(chapters::parse_chapter_list(rows, &manga.key, show_locked));
            manga.catalog = chapters::list_catalog(show_locked);
        }
        Ok(manga)
    }

    fn get_page_list(manga: Manga, chapter: Chapter) -> Result<Vec<Page>> {
        let response =
            helpers::page_request(&helpers::get_chapter_url(&chapter.key, &manga.key)).send()?;
        helpers::check_response(response.status, &response.body)?;
        let html = std::str::from_utf8(&response.body).map_err(|_| pages_missing())?;
        let props = astro::props(html, "ChapterReader");
        match props.first() {
            Some(props) => reader_pages(props, &chapter),
            None if chapter.paywalled == Some(true) => Err(locked_error()),
            None => Err(pages_missing()),
        }
    }
}

ito_rs::export_manga_plugin!(AsuraScans);

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::models::ContentKind;
    use serde_json::json;

    #[test]
    fn real_reader_pages_keep_order_and_locked_pages_ask_for_login() {
        let chapter = Chapter::new("102", ContentKind::Images);
        let props = astro::props(include_str!("fixtures/reader_open.html"), "ChapterReader");
        let pages = reader_pages(&props[0], &chapter).expect("open reader");
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[2].index, 2);
        let PageContent::Url(url) = &pages[0].content else {
            panic!("image URL")
        };
        assert!(url.contains("/chapters/damn-reincarnation/102/"));
        let props = astro::props(include_str!("fixtures/reader_locked.html"), "ChapterReader");
        assert!(
            matches!(reader_pages(&props[0], &chapter), Err(Error::NeedsLogin(_))),
            "reader lock does not depend on old chapter metadata"
        );
    }

    #[test]
    fn incomplete_reader_data_is_never_a_partial_success() {
        let chapter = Chapter::new("1", ContentKind::Images);
        for props in [
            json!({}),
            json!({"pages": []}),
            json!({"pages":[{"url":"https://cdn.example/1"},{}]}),
        ] {
            assert!(matches!(
                reader_pages(&props, &chapter),
                Err(Error::Host(_))
            ));
        }
        let locked = Chapter {
            paywalled: Some(true),
            ..chapter
        };
        assert!(matches!(
            reader_pages(&json!({}), &locked),
            Err(Error::NeedsLogin(_))
        ));
        assert!(matches!(
            reader_pages(&json!({"isLocked":false}), &locked),
            Err(Error::Host(_))
        ));
    }
}
