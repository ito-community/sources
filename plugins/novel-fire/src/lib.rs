use ito_rs::export_novel_plugin;
use ito_rs::html::Node;
use ito_rs::models::novel::{Chapter, ContentRating, Novel, PageResult, Status as NovelStatus};
use ito_rs::models::{ContentKind, FilterItem, HomeLayout, Listing, Page, PageContent};
use ito_rs::net::{NetResponse, Request};
use ito_rs::provider::NovelProvider;
use ito_rs::{Error, Result};
use serde::Deserialize;

mod browse;
mod tags;
mod time;

fn settings_form() -> ito_rs::controls::SettingsForm {
    use ito_rs::controls::{ChoiceOption, Control, ControlSection, OptionSource, SettingsForm};
    SettingsForm::new(vec![
        ControlSection::new("chapters", "Chapters").control(
            Control::toggle("chapter_dates", "Load chapter publication dates", false)
                .summary("Fetch dated chapter pages instead of the compact list. Adds one request per 100 chapters and can be slower for long novels."),
        ),
        ControlSection::new("search", "Search").control(
            Control::select("search_in", "Search in", OptionSource::inline(vec![
                ChoiceOption::new("title", "Title"),
                ChoiceOption::new("author", "Author"),
                ChoiceOption::new("both", "Title and author"),
            ]), Some("title".into())),
        ),
    ])
}

const BASE_URL: &str = "https://novelfire.net";

pub struct NovelFire;

/// Where Novel Fire now sends chapter readers: a loading page on this host, whose script points at the chapter
/// on `CHAPTER_MIRROR`. Only these hosts are followed, and only to a chapter page.
const REDIRECT_PAGE: &str = "https://readnovel.site/";
const CHAPTER_MIRROR: &str = "https://novelphoenix.com/novel/";

/// The body of a successful answer. Any other answer is an error, never an empty page: a rate-limit or error
/// page read as one would end a chapter list early or show up as a chapter's text.
fn success_body(res: NetResponse) -> Result<Vec<u8>> {
    match res.status {
        200..=299 => Ok(res.body),
        404 => Err(Error::NotFound(
            "Novel Fire doesn't have this page anymore.".to_string(),
        )),
        429 => Err(Error::Server(
            "Novel Fire is limiting requests. Try again in a minute.".to_string(),
        )),
        status => Err(Error::Server(format!(
            "Novel Fire answered with HTTP {status}."
        ))),
    }
}

/// The page at `url`, parsed.
fn fetch_page(url: &str) -> Result<Node> {
    Ok(Node::new(&success_body(Request::get(url).send()?)?))
}

/// A chapter's page. Novel Fire moves chapters to its mirror through a loading page: when the page has no
/// chapter text and points at the chapter on the mirror, the mirror's page is read instead.
fn chapter_page(url: &str) -> Result<Node> {
    let mut res = Request::get(url).send()?;
    // A host that doesn't follow a redirect to another site answers with the redirect itself.
    if (300..=399).contains(&res.status)
        && let Some(location) = header(&res, "location").filter(|l| l.starts_with(REDIRECT_PAGE))
    {
        res = Request::get(&location).send()?;
    }
    let body = success_body(res)?;
    let html = Node::new(&body);
    if !html.select("#content p")?.is_empty() {
        return Ok(html);
    }
    match mirror_target(&String::from_utf8_lossy(&body)) {
        Some(target) => fetch_page(&target),
        None => Ok(html),
    }
}

fn header(res: &NetResponse, name: &str) -> Option<String> {
    res.headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

/// The mirror chapter a loading page's script sends the reader to, without its query. `None` for any other page
/// or any other destination.
fn mirror_target(page: &str) -> Option<String> {
    let assignment = &page[page.find("window.location.href")?..];
    let quoted = &assignment[assignment.find('"')? + 1..];
    let url = quoted[..quoted.find('"')?].replace("\\/", "/");
    let url = url.split(['?', '#']).next()?.to_string();
    let path = url.strip_prefix(CHAPTER_MIRROR)?;
    let valid = !path.is_empty()
        && path.split('/').count() == 2
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'/');
    valid.then_some(url)
}

/// Builds one chapter from a row of the chapter list: the anchor's `href`, its `title`
/// attribute, and the row's chapter number text when the row has one.
fn chapter_from_row(href: Option<String>, title: &str, chapter_no: Option<&str>) -> Chapter {
    let key = href
        .as_deref()
        .map(|h| h.split('/').next_back().unwrap_or_default().to_string())
        .unwrap_or_default();
    Chapter {
        title: browse::chapter_title(title),
        chapter: chapter_no.and_then(|n| n.trim().parse::<f64>().ok()),
        url: href,
        ..Chapter::new(key, ContentKind::Text)
    }
}

/// The site's numeric id for a series, from its page: chapter lists are fetched by it.
fn series_id(book: &Node) -> Result<Option<String>> {
    let Some(report) = book.select("#novel-report")?.into_iter().next() else {
        return Ok(None);
    };
    Ok(report
        .attr("report-post_id")?
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())))
}

/// Every chapter of the series, in one request, or `None` when the list can't be read as expected.
fn full_chapter_list(novel_key: &str, series_id: &str) -> Option<Vec<Chapter>> {
    let url = format!(
        "{BASE_URL}/ajax/listChapterDataAjax?draw=1\
         &columns%5B0%5D%5Bdata%5D=n_sort&columns%5B0%5D%5Bname%5D=cmm_posts_detail.n_sort\
         &columns%5B0%5D%5Bsearchable%5D=true&columns%5B0%5D%5Borderable%5D=true\
         &columns%5B0%5D%5Bsearch%5D%5Bvalue%5D=&columns%5B0%5D%5Bsearch%5D%5Bregex%5D=false\
         &order%5B0%5D%5Bcolumn%5D=0&order%5B0%5D%5Bdir%5D=asc&start=0&length=-1\
         &search%5Bvalue%5D=&search%5Bregex%5D=false&post_id={series_id}&only_bookmark=false"
    );
    let mut request = Request::get(&url);
    request.header("Accept", "application/json");
    request.header("X-Requested-With", "XMLHttpRequest");
    request.header("Referer", &format!("{BASE_URL}/book/{novel_key}"));
    let res = request.send().ok()?;
    if !(200..=299).contains(&res.status) {
        return None;
    }
    chapters_from_list(novel_key, &res.body)
}

#[derive(Deserialize)]
struct ChapterList {
    #[serde(rename = "recordsTotal")]
    records_total: usize,
    data: Vec<ChapterListRow>,
}

#[derive(Deserialize)]
struct ChapterListRow {
    n_sort: serde_json::Number,
    title: String,
}

/// The chapters in a chapter-list answer, built as the paged list builds its rows. `None` when the answer is not
/// the whole list (fewer rows than it counts, none at all) or a chapter has no whole number to address it by.
fn chapters_from_list(novel_key: &str, body: &[u8]) -> Option<Vec<Chapter>> {
    let list: ChapterList = serde_json::from_slice(body).ok()?;
    if list.data.is_empty() || list.data.len() != list.records_total {
        return None;
    }
    list.data
        .into_iter()
        .map(|row| {
            let number = row.n_sort.as_u64()?.to_string();
            let href = format!("/book/{novel_key}/chapter-{number}");
            Some(chapter_from_row(
                Some(href),
                &decode_entities(&row.title),
                Some(&number),
            ))
        })
        .collect()
}

/// `text` with the HTML character references the chapter list escapes titles with decoded.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let decoded = rest.find(';').filter(|end| *end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .map(|hex| u32::from_str_radix(hex, 16))
                    .or_else(|| name.strip_prefix('#').map(str::parse::<u32>))
                    .and_then(|n| n.ok())
                    .and_then(char::from_u32),
            }?;
            Some((ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// One parsed chapter page and the site's advertised list size, when available.
struct ChapterPage {
    rows: Vec<Chapter>,
    has_next: bool,
    advertised_total: Option<usize>,
}

struct ChapterListing {
    chapters: Vec<Chapter>,
    completeness: ito_rs::models::CatalogCompleteness,
}

/// Combines pages only while each adds new chapter keys, and confirms completeness against the total.
fn traverse_chapter_pages(mut fetch: impl FnMut(i32) -> Result<ChapterPage>) -> Result<ChapterListing> {
    use std::collections::HashSet;
    use ito_rs::catalog::{MAX_CHAPTERS, validate_chapters};
    use ito_rs::models::CatalogCompleteness;
    let mut chapters = Vec::new();
    let mut keys = HashSet::new();
    let mut page_number = 1;
    let mut advertised_total = None;
    loop {
        let page = fetch(page_number)?;
        if page.rows.is_empty() {
            return Err(Error::Host("Novel Fire returned an empty chapter page".into()));
        }
        if let Some(total) = page.advertised_total {
            advertised_total = Some(total);
        }
        let before = chapters.len();
        for chapter in page.rows {
            if chapter.key.is_empty() || chapter.url.is_none() {
                return Err(Error::Host("Novel Fire returned an invalid chapter row".into()));
            }
            if !keys.insert(chapter.key.clone()) {
                return Err(Error::Host("Novel Fire repeated a chapter row".into()));
            }
            chapters.push(chapter);
            if chapters.len() == MAX_CHAPTERS {
                break;
            }
        }
        if chapters.len() == before {
            return Err(Error::Host("Novel Fire chapter pagination made no progress".into()));
        }
        if chapters.len() == MAX_CHAPTERS {
            return Ok(ChapterListing { chapters, completeness: CatalogCompleteness::Partial });
        }
        // The list holds 100 chapters a page; a small margin allows for a total that rounds up.
        let page_cap = advertised_total.map(|total| total / 100 + 2);
        let exhausted = !page.has_next || page_cap.is_some_and(|cap| page_number as usize >= cap);
        if exhausted {
            let completeness = match advertised_total {
                Some(total) if total == chapters.len() => CatalogCompleteness::Complete,
                Some(total) if total > chapters.len() => CatalogCompleteness::Partial,
                _ => CatalogCompleteness::Unknown,
            };
            validate_chapters(&chapters)
                .map_err(|_| Error::Host("Novel Fire returned an invalid chapter list".into()))?;
            return Ok(ChapterListing { chapters, completeness });
        }
        page_number += 1;
    }
}

/// The site's advertised chapter count in the meta description, if present.
fn advertised_total(description: &str) -> Option<usize> {
    description
        .split("A total of ")
        .nth(1)
        .and_then(|text| text.split(" chapters").next())
        .and_then(|count| count.parse().ok())
}

/// The chapters from the site's paged HTML list, 100 a page.
fn paged_chapter_list(novel_key: &str) -> Result<ChapterListing> {
    traverse_chapter_pages(|page| {
        let url = format!("{BASE_URL}/book/{novel_key}/chapters?page={page}");
        let html = fetch_page(&url)?;
        let advertised_total = html
            .select("meta[name=description]")?
            .first()
            .map(|node| node.attr("content"))
            .transpose()?
            .flatten()
            .and_then(|description| advertised_total(&description));
        let chapter_nodes = html.select(".chapter-list > li")?;
        if chapter_nodes.is_empty() {
            return Err(Error::Host("Novel Fire returned a chapter page without its chapter list".into()));
        }
        let mut rows = Vec::with_capacity(chapter_nodes.len());
        for node in chapter_nodes {
            let a = node.select("a")?.into_iter().next()
                .ok_or_else(|| Error::Host("Novel Fire returned a chapter row without a link".into()))?;
            let href = a.attr("href")?.filter(|href| !href.is_empty())
                .ok_or_else(|| Error::Host("Novel Fire returned a chapter row without a URL".into()))?;
            let title = a.attr("title")?.unwrap_or_default();
            let chapter_no = node.select(".chapter-no")?.into_iter().next()
                .map(|number| number.text()).transpose()?;
            let mut chapter = chapter_from_row(Some(href), &title, chapter_no.as_deref());
            chapter.date_updated = node.select("time[datetime]")?.first()
                .map(|time| time.attr("datetime")).transpose()?.flatten()
                .and_then(|date| time::datetime(&date));
            rows.push(chapter);
        }
        let has_next = !html.select("a[rel=next]")?.is_empty();
        Ok(ChapterPage { rows, has_next, advertised_total })
    })
}

impl NovelProvider for NovelFire {
    fn get_home() -> Result<HomeLayout> {
        browse::home()
    }

    fn get_novel_list(listing: Listing, page: i32) -> Result<PageResult> {
        browse::listing(&listing.id, page)
    }

    fn get_search_capabilities() -> Result<ito_rs::controls::SearchCapabilities> {
        Ok(browse::capabilities())
    }

    fn get_settings_form() -> Result<ito_rs::controls::SettingsForm> {
        Ok(settings_form())
    }

    fn get_option_page(
        request: ito_rs::controls::OptionRequest,
    ) -> Result<ito_rs::controls::OptionPage> {
        tags::options(request)
    }

    fn get_search_suggestions(query: &str) -> Result<Vec<ito_rs::controls::SearchSuggestion>> {
        browse::suggestions(query)
    }

    fn get_search_novel_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        browse::search(query, page, &filters)
    }

    fn get_novel_update(novel: Novel, needs_details: bool, needs_chapters: bool) -> Result<Novel> {
        let mut updated_novel = novel;

        let mut book = None;
        if needs_details {
            let url = format!("{}/book/{}", BASE_URL, updated_novel.key);
            let html = fetch_page(&url)?;

            let cover_node = html.select(".cover img")?.into_iter().next();
            if let Some(n) = cover_node
                && let Some(src) = n.attr("src")?
            {
                updated_novel.cover = Some(src);
            }

            let title_node = html.select(".main-head .novel-title")?.into_iter().next();
            if let Some(n) = title_node {
                updated_novel.title = n.text()?;
            }

            let authors = html
                .select(".author a")?
                .into_iter()
                .map(|n| n.text().map(|t| t.trim().to_string()))
                .collect::<Result<Vec<_>>>()?;
            if !authors.is_empty() {
                updated_novel.authors = Some(authors);
            }

            let desc_nodes = html.select("#info .content p")?;
            let mut desc_parts = Vec::new();
            for n in desc_nodes {
                desc_parts.push(n.text()?);
            }
            if !desc_parts.is_empty() {
                updated_novel.description = Some(desc_parts.join("\n\n"));
            }

            let tag_nodes = html.select(".categories ul li a, .tags a.tag")?;
            let mut tags = Vec::new();
            for n in tag_nodes {
                let tag = n.text()?.trim().to_string();
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
            if !tags.is_empty() {
                updated_novel.tags = Some(tags);
            }

            updated_novel.status = browse::status(
                &browse::text(&html, ".header-stats .completed, .header-stats .ongoing")?
                    .unwrap_or_default(),
            );
            updated_novel.content_rating = ContentRating::Safe;
            updated_novel.url = Some(url);
            book = Some(html);
        }

        if needs_chapters {
            let dated = ito_rs::controls::ControlValues::settings(&settings_form())
                .toggle("chapter_dates")?;
            // The compact AJAX list has no timestamps. The optional dated list uses
            // the site's paginated HTML instead of adding a request for every chapter.
            let listed = if dated {
                None
            } else {
                match book.as_ref() {
                    Some(html) => {
                        series_id(html)?.and_then(|id| full_chapter_list(&updated_novel.key, &id))
                    }
                    None => {
                        let html = fetch_page(&format!("{}/book/{}", BASE_URL, updated_novel.key))?;
                        series_id(&html)?.and_then(|id| full_chapter_list(&updated_novel.key, &id))
                    }
                }
            };
            let listing = match listed {
                Some(chapters) => ChapterListing {
                    chapters,
                    completeness: ito_rs::models::CatalogCompleteness::Complete,
                },
                None => paged_chapter_list(&updated_novel.key)?,
            };
            updated_novel.chapters = Some(listing.chapters);
            updated_novel.catalog = Some(ito_rs::models::ChapterCatalog {
                scope: ito_rs::models::CatalogScope::Visible,
                completeness: listing.completeness,
            });
        }

        Ok(updated_novel)
    }

    fn get_chapter_content(novel: Novel, chapter: Chapter) -> Result<Vec<Page>> {
        let url = format!("{}/book/{}/{}", BASE_URL, novel.key, chapter.key);
        let html = chapter_page(&url)?;

        let mut content_list = Vec::new();
        let p_nodes = html.select("#content p")?;
        if p_nodes.is_empty() {
            return Err(Error::Server(
                "Novel Fire's page for this chapter has no chapter text.".to_string(),
            ));
        }

        for (index, node) in p_nodes.into_iter().enumerate() {
            let content = node.text()?;

            if content.starts_with('[') && content.ends_with(']') {
                let quote = content[1..content.len() - 1].to_string();
                content_list.push(Page {
                    index: index as i32,
                    content: PageContent::Text(quote),
                    has_description: false,
                    description: None,
                    headers: None,
                });
            } else if content == "***" {
                content_list.push(Page {
                    index: index as i32,
                    content: PageContent::Text("---".to_string()),
                    has_description: false,
                    description: None,
                    headers: None,
                });
            } else {
                content_list.push(Page {
                    index: index as i32,
                    content: PageContent::Text(content),
                    has_description: false,
                    description: None,
                    headers: None,
                });
            }
        }

        let current_len = content_list.len() as i32;
        content_list.push(Page {
            index: current_len,
            content: PageContent::Text("---".to_string()),
            has_description: false,
            description: None,
            headers: None,
        });

        let review_link = format!("LINK: [click here for chapter reviews.]({})", url);
        content_list.push(Page {
            index: current_len + 1,
            content: PageContent::Text(review_link),
            has_description: false,
            description: None,
            headers: None,
        });

        Ok(content_list)
    }
}

export_novel_plugin!(NovelFire);

#[cfg(test)]
mod tests {
    use super::{
        ChapterPage, advertised_total, chapter_from_row, chapters_from_list, decode_entities,
        mirror_target, traverse_chapter_pages,
    };

    /// Chapter-list rows of a saved page, as (anchor href, anchor title, chapter number text).
    const CHAPTER_ROWS: &[(&str, &str, &str)] = &[
        (
            "/book/shadow-slave/chapter-1",
            "Chapter 1 - 1: Nightmare Begins",
            "1",
        ),
        (
            "/book/shadow-slave/chapter-2",
            "Chapter 2 - 2: Slave Caravan",
            "2",
        ),
        (
            "/book/shadow-slave/chapter-3",
            "Chapter 3 - 3: The Strings of Fate",
            "3",
        ),
        (
            "/book/shadow-slave/chapter-50",
            "Chapter 50 - 50: Death Trap",
            "50",
        ),
        (
            "/book/shadow-slave/chapter-100",
            "Chapter 100 - 100: Clear Conscience",
            "100",
        ),
    ];

    #[test]
    fn chapter_keys_are_stable() {
        let keys: Vec<String> = CHAPTER_ROWS
            .iter()
            .map(|(href, title, no)| chapter_from_row(Some(href.to_string()), title, Some(no)).key)
            .collect();
        assert_eq!(
            keys,
            [
                "chapter-1",
                "chapter-2",
                "chapter-3",
                "chapter-50",
                "chapter-100"
            ]
        );
    }

    /// The one-request list gives the same chapters as the paged list's rows, titles unescaped.
    #[test]
    fn the_full_list_builds_the_same_chapters_as_the_paged_rows() {
        let body = br#"{"draw":1,"recordsTotal":3,"recordsFiltered":3,"data":[
            {"n_sort":1,"slug":"chapter-1-1-nightmare-begins","title":"Chapter 1 - 1: Nightmare Begins"},
            {"n_sort":2,"slug":"chapter-2","title":"Chapter 2 - 2: Let&#039;s see &amp; explain"},
            {"n_sort":50,"slug":"chapter-50","title":"Chapter 50 - 50: Death Trap"}]}"#;
        let listed = chapters_from_list("shadow-slave", body).unwrap();
        let paged = [
            (
                "/book/shadow-slave/chapter-1",
                "Chapter 1 - 1: Nightmare Begins",
                "1",
            ),
            (
                "/book/shadow-slave/chapter-2",
                "Chapter 2 - 2: Let's see & explain",
                "2",
            ),
            (
                "/book/shadow-slave/chapter-50",
                "Chapter 50 - 50: Death Trap",
                "50",
            ),
        ]
        .map(|(href, title, number)| chapter_from_row(Some(href.to_string()), title, Some(number)));
        assert_eq!(listed.len(), paged.len());
        for (a, b) in listed.iter().zip(paged.iter()) {
            assert_eq!(a.key, b.key);
            assert_eq!(a.title, b.title);
            assert_eq!(a.chapter, b.chapter);
            assert_eq!(a.url, b.url);
        }
        assert_eq!(listed[1].title.as_deref(), Some("Let's see & explain"));
    }


    #[test]
    fn chapter_pages_confirm_totals_and_reject_repeats() {
        use ito_rs::models::CatalogCompleteness;
        let rows = || {
            vec![chapter_from_row(
                Some("/book/x/chapter-1".into()),
                "Chapter 1",
                Some("1"),
            )]
        };
        let listing = traverse_chapter_pages(|page| {
            assert_eq!(page, 1);
            Ok(ChapterPage {
                rows: rows(),
                has_next: false,
                advertised_total: Some(1),
            })
        })
        .expect("valid terminal page");
        assert_eq!(listing.chapters.len(), 1);
        assert_eq!(listing.completeness, CatalogCompleteness::Complete);

        let listing = traverse_chapter_pages(|_| {
            Ok(ChapterPage {
                rows: rows(),
                has_next: false,
                advertised_total: Some(2),
            })
        })
        .expect("valid partial terminal page");
        assert_eq!(listing.completeness, CatalogCompleteness::Partial);

        let repeated = traverse_chapter_pages(|_| {
            Ok(ChapterPage {
                rows: rows(),
                has_next: true,
                advertised_total: None,
            })
        });
        assert!(repeated.is_err());
    }

    #[test]
    fn chapter_page_fetch_errors_propagate() {
        let mut calls = 0;
        let result = traverse_chapter_pages(|_| {
            calls += 1;
            if calls == 1 {
                Ok(ChapterPage {
                    rows: vec![chapter_from_row(
                        Some("/book/x/chapter-1".into()),
                        "Chapter 1",
                        Some("1"),
                    )],
                    has_next: true,
                    advertised_total: Some(2),
                })
            } else {
                Err(ito_rs::Error::Host("fetch failed".into()))
            }
        });
        assert!(result.is_err());
        assert_eq!(calls, 2);
    }

    #[test]
    fn advertised_chapter_total_is_read_from_description() {
        assert_eq!(
            advertised_total("A total of 3257 chapters have been translated."),
            Some(3257)
        );
        assert_eq!(advertised_total("no chapter count"), None);
    }
    /// Anything but the whole list sends the plugin back to the paged list.
    #[test]
    fn a_partial_or_unexpected_list_is_not_used() {
        let short = br#"{"recordsTotal":2334,"data":[{"n_sort":1,"title":"Chapter 1 - 1: A"}]}"#;
        assert!(chapters_from_list("x", short).is_none());
        assert!(chapters_from_list("x", br#"{"recordsTotal":0,"data":[]}"#).is_none());
        let fractional = br#"{"recordsTotal":1,"data":[{"n_sort":1.5,"title":"Chapter 1.5 - A"}]}"#;
        assert!(chapters_from_list("x", fractional).is_none());
        assert!(chapters_from_list("x", br#"{"message":"Server Error"}"#).is_none());
        assert!(chapters_from_list("x", b"<html>Too Many Requests</html>").is_none());
    }

    #[test]
    fn entities_decode_and_stray_ampersands_stay() {
        assert_eq!(
            decode_entities("A &amp; B &lt;C&gt; &quot;D&quot; &#039;E&#39; &#x2014; &apos;"),
            "A & B <C> \"D\" 'E' — '"
        );
        assert_eq!(
            decode_entities("Tom & Jerry &unknown; &#xZZ;"),
            "Tom & Jerry &unknown; &#xZZ;"
        );
    }

    /// The loading page Novel Fire sends chapter readers through points at the chapter on its mirror.
    #[test]
    fn the_loading_page_leads_only_to_a_chapter_on_the_mirror() {
        let page = r#"<html><head><title>Loading...</title></head><body><script>setTimeout(() => {
            window.location.href = "https:\/\/novelphoenix.com\/novel\/reverend-insanity\/chapter-1168?noti=1";
        }, 5);</script></body></html>"#;
        assert_eq!(
            mirror_target(page).as_deref(),
            Some("https://novelphoenix.com/novel/reverend-insanity/chapter-1168")
        );
        for elsewhere in [
            r#"window.location.href = "https://evil.example/novel/a/chapter-1";"#,
            r#"window.location.href = "https://novelphoenix.com.evil/novel/a/chapter-1";"#,
            r#"window.location.href = "https://novelphoenix.com/novel/a";"#,
            r#"window.location.href = "https://novelphoenix.com/novel/a/chapter-1/../../x";"#,
            "<html>no script</html>",
        ] {
            assert_eq!(mirror_target(elsewhere), None, "{elsewhere}");
        }
    }
}
