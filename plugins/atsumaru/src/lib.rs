//! Atsumaru (atsu.moe): comics and novels, with discovery and filtering driven by settings.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use ito_rs::catalog::{
    MAX_ABS_DATE, MAX_ABS_NUMBER, MAX_KEY_BYTES, MAX_SCANLATOR_NAME_BYTES, MAX_TITLE_BYTES,
};
use ito_rs::models::manga::{self, ContentRating, Manga, Viewer};
use ito_rs::models::novel::{self, Novel};
use ito_rs::models::{
    Chapter, ContentKind, FilterItem, HomeLayout, LinkValue, Listing, MediaEntry, MediaKind,
    MediaPageResult, Page, PageContent, SettingIssue, SettingsAction, SettingsSchema,
};
use ito_rs::net::{NetResponse, Request};
use ito_rs::provider::SourceProvider;
use ito_rs::{Error, Result};
use serde::de::DeserializeOwned;

mod chapters;
mod controls;
mod home;
mod links;
mod models;
mod query;
mod settings;

use models::{
    ChapterItem, ChapterListResponse, Creator, FeedItem, FeedResponse, NovelChapterResponse,
    ReadChapterResponse, Scanlator, SearchDocument, SearchResponse, Series, SeriesResponse,
    Taxonomy, Term,
};
use query::{Medium, PAGE_SIZE, SearchIds};
use settings::{ContentPreferences, Preferences, Rating, Section, SectionSource, Sort};

const API: &str = "https://atsu.moe/api";
const CHECK_FILTERS: &str = "check_filter_names";

pub struct Atsumaru;

/// A GET request for an Atsumaru endpoint.
fn get_request(url: &str) -> Request {
    let mut request = Request::get(url);
    request.header("Referer", "https://atsu.moe/");
    request
}

fn get_json<T: DeserializeOwned>(url: &str) -> Result<T> {
    let response = get_request(url).send()?;
    decode(response.status, &response.body)
}

/// Checks the status before decoding; bodies never appear in errors.
fn decode<T: DeserializeOwned>(status: i32, body: &[u8]) -> Result<T> {
    match status {
        200..=299 => serde_json::from_slice(body).map_err(|_| {
            Error::Host("Atsumaru sent a response the plugin does not understand".into())
        }),
        404 => Err(Error::NotFound(
            "Atsumaru couldn't find what was requested".into(),
        )),
        _ => Err(Error::Server(format!(
            "Atsumaru answered with HTTP {status}"
        ))),
    }
}

thread_local! {
    static TAXONOMY: RefCell<Option<Rc<Taxonomy>>> = const { RefCell::new(None) };
}

/// Genre and tag names, cached per instance and fetched only when resolving named filters.
fn taxonomy() -> Result<Rc<Taxonomy>> {
    if let Some(cached) = TAXONOMY.with_borrow(Clone::clone) {
        return Ok(cached);
    }
    let fetched = Rc::new(get_json::<Taxonomy>(&format!(
        "{API}/explore/availableFilters"
    ))?);
    TAXONOMY.set(Some(Rc::clone(&fetched)));
    Ok(fetched)
}

fn unknown_filter_name() -> Error {
    Error::NeedsSetup(
        "A genre or tag name in Atsumaru's settings doesn't exist on the site. \
         Use Check filter names in the source settings to find it."
            .into(),
    )
}

/// Ids for names entered in settings; resolving needs the taxonomy only when one is set.
fn ids(names: &[String], terms: impl FnOnce(&Taxonomy) -> &[Term]) -> Result<Vec<String>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let taxonomy = taxonomy()?;
    query::resolve(names, terms(&taxonomy)).map_err(|_| unknown_filter_name())
}

/// Loads the settings, refusing to run with settings that can't be honoured.
fn preferences() -> Result<Preferences> {
    let preferences = Preferences::load();
    match preferences.issues().first() {
        Some(issue) => Err(Error::NeedsSetup(format!(
            "Atsumaru's settings need attention: {}",
            issue.message
        ))),
        None => Ok(preferences),
    }
}

/// Converts the site rating to the app's three levels. Without a site rating, adult titles
/// count as explicit and others take the most the settings allow, capped at Suggestive.
fn content_rating(site: Option<&str>, adult: bool, ceiling: Rating) -> ContentRating {
    if adult {
        return ContentRating::Nsfw;
    }
    match site
        .and_then(Rating::parse)
        .unwrap_or(ceiling.min(Rating::Suggestive))
    {
        Rating::Safe => ContentRating::Safe,
        Rating::Suggestive => ContentRating::Suggestive,
        Rating::Erotica | Rating::Pornographic => ContentRating::Nsfw,
    }
}

fn manga_status(status: Option<&str>) -> manga::Status {
    match status {
        Some("Ongoing") => manga::Status::Ongoing,
        Some("Completed") => manga::Status::Completed,
        Some("Hiatus") => manga::Status::Hiatus,
        Some("Canceled" | "Cancelled") => manga::Status::Cancelled,
        _ => manga::Status::Unknown,
    }
}

fn novel_status(status: Option<&str>) -> novel::Status {
    match status {
        Some("Ongoing") => novel::Status::Ongoing,
        Some("Completed") => novel::Status::Completed,
        Some("Hiatus") => novel::Status::Hiatus,
        Some("Canceled" | "Cancelled") => novel::Status::Cancelled,
        _ => novel::Status::Unknown,
    }
}

fn novel_rating(rating: &ContentRating) -> novel::ContentRating {
    match rating {
        ContentRating::Safe => novel::ContentRating::Safe,
        ContentRating::Suggestive => novel::ContentRating::Suggestive,
        ContentRating::Nsfw => novel::ContentRating::Nsfw,
    }
}

/// Default reading mode from the title's origin. Japanese manga reads right to left; everything
/// else keeps the vertical scroll this source has always used.
fn viewer(origin: Option<&str>) -> Viewer {
    match origin {
        Some("Manga") => Viewer::Rtl,
        _ => Viewer::Webtoon,
    }
}

fn is_novel(medium: Option<&str>) -> bool {
    medium == Some("Novel")
}

fn nsfw(rating: &ContentRating) -> i32 {
    i32::from(matches!(rating, ContentRating::Nsfw))
}

/// A catalog entry before it becomes a manga or a novel.
struct Listed {
    id: String,
    title: String,
    cover: Option<String>,
    medium: Option<String>,
    origin: Option<String>,
    status: Option<String>,
    authors: Option<Vec<String>>,
    rating: ContentRating,
    extras: home::Extras,
}

impl Listed {
    fn from_document(document: SearchDocument, ceiling: Rating) -> Self {
        let extras = home::Extras {
            score: document.mb_rating,
            summary: document.synopsis,
            year: document.release_year,
            chapters: document.chapter_count,
            genre_ids: document.genre_ids.unwrap_or_default(),
            ..Default::default()
        };
        let rating = content_rating(
            document.mb_content_rating.as_deref(),
            document.is_adult.unwrap_or(false),
            ceiling,
        );
        Listed {
            title: display_title(document.title, document.english_title, &document.id),
            cover: document.poster.as_deref().and_then(links::image_url),
            id: document.id,
            medium: document.medium,
            origin: document.origin,
            status: document.status,
            authors: document.authors.filter(|authors| !authors.is_empty()),
            rating,
            extras,
        }
    }

    fn into_home(mut self) -> home::Item {
        let extras = std::mem::take(&mut self.extras);
        let mut extras = extras;
        extras.origin = self.origin.clone();
        home::Item {
            entry: self.into_entry(),
            extras,
        }
    }

    fn into_entry(self) -> MediaEntry {
        let novel = is_novel(self.medium.as_deref());
        let url = Some(links::series_url(&self.id, novel));
        if novel {
            MediaEntry::Novel(Novel {
                key: self.id,
                title: self.title,
                authors: self.authors,
                artist: None,
                description: None,
                tags: None,
                cover: self.cover,
                url,
                status: novel_status(self.status.as_deref()),
                nsfw: nsfw(&self.rating),
                content_rating: novel_rating(&self.rating),
                chapters: None,
                catalog: None,
            })
        } else {
            MediaEntry::Manga(Manga {
                key: self.id,
                title: self.title,
                authors: self.authors,
                artist: None,
                description: None,
                tags: None,
                cover: self.cover,
                url,
                status: manga_status(self.status.as_deref()),
                nsfw: nsfw(&self.rating),
                content_rating: self.rating,
                viewer: viewer(self.origin.as_deref()),
                chapters: None,
                catalog: None,
            })
        }
    }
}

/// The site's title, then its English title, then the id, so an entry is never untitled.
fn display_title(title: String, english: Option<String>, id: &str) -> String {
    [Some(title), english]
        .into_iter()
        .flatten()
        .find(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.to_owned())
}

fn search_page(url: &str, page: i32, ceiling: Rating) -> Result<MediaPageResult> {
    search_result(&get_request(url).send()?, page, ceiling)
}

/// Reads a search response into one page of entries.
fn search_result(response: &NetResponse, page: i32, ceiling: Rating) -> Result<MediaPageResult> {
    let response: SearchResponse = decode(response.status, &response.body)?;
    let shown = usize::try_from(page.max(1))
        .unwrap_or(1)
        .saturating_mul(PAGE_SIZE);
    Ok(MediaPageResult {
        has_next_page: response.found > shown,
        entries: response
            .hits
            .into_iter()
            .map(|hit| Listed::from_document(hit.document, ceiling).into_entry())
            .collect(),
    })
}

fn search_loaded(response: &NetResponse, page: i32, ceiling: Rating) -> Result<home::Loaded> {
    let response: SearchResponse = decode(response.status, &response.body)?;
    let shown = usize::try_from(page.max(1))
        .unwrap_or(1)
        .saturating_mul(PAGE_SIZE);
    Ok(home::Loaded {
        has_next_page: response.found > shown,
        items: response
            .hits
            .into_iter()
            .map(|hit| Listed::from_document(hit.document, ceiling).into_home())
            .collect(),
    })
}

/// Site documents for specific series, in no particular order.
fn lookup(ids: &[&str]) -> Result<Vec<SearchDocument>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    lookup_documents(&get_request(&query::lookup_url(ids)).send()?)
}

/// Reads a catalog lookup response into its documents.
fn lookup_documents(response: &NetResponse) -> Result<Vec<SearchDocument>> {
    let response: SearchResponse = decode(response.status, &response.body)?;
    Ok(response.hits.into_iter().map(|hit| hit.document).collect())
}

fn blocked_tag_ids(preferences: &Preferences) -> Result<Vec<String>> {
    ids(&preferences.content.excluded_tags, |taxonomy| {
        &taxonomy.tags
    })
}

fn search_catalog(
    query: &str,
    page: i32,
    kind: Option<MediaKind>,
    filters: &[FilterItem],
) -> Result<MediaPageResult> {
    let preferences = controls::search_preferences(
        |key| ito_rs::defaults::get(key).ok().flatten(),
        filters,
        kind,
    )?;
    let ceiling = preferences.content.max_rating;
    let mediums = query::mediums(&preferences.content, kind);
    if mediums.is_empty() {
        return Ok(empty_page());
    }
    if let Some(id) = links::series_id(query) {
        return pasted_link(&id, &mediums, ceiling);
    }
    let search = &preferences.search;
    let search_ids = SearchIds {
        include_genres: ids(&search.include_genres, |taxonomy| &taxonomy.genres)?,
        exclude_genres: ids(&search.exclude_genres, |taxonomy| &taxonomy.genres)?,
        include_tags: ids(&search.include_tags, |taxonomy| &taxonomy.tags)?,
    };
    let blocked = blocked_tag_ids(&preferences)?;
    query::validate_search_ids(&search_ids, &blocked)?;
    let mut filters = query::catalog_filters(&preferences.content, &mediums, &blocked);
    filters.extend(query::search_filters(search, &search_ids));
    search_page(
        &query::search_url(query, page, filters, search.sort),
        page,
        ceiling,
    )
}

/// A pasted site link finds its series directly, ignoring search filters but not the media
/// shown.
fn pasted_link(id: &str, mediums: &[Medium], ceiling: Rating) -> Result<MediaPageResult> {
    let shown = |document: &SearchDocument| {
        let medium = if is_novel(document.medium.as_deref()) {
            Medium::Novel
        } else {
            Medium::Comic
        };
        document.id == id && mediums.contains(&medium)
    };
    let entries = lookup(&[id])?
        .into_iter()
        .filter(shown)
        .map(|document| Listed::from_document(document, ceiling).into_entry())
        .collect();
    Ok(MediaPageResult {
        entries,
        has_next_page: false,
    })
}

fn empty_page() -> MediaPageResult {
    MediaPageResult {
        entries: Vec::new(),
        has_next_page: false,
    }
}

/// The media a section shows under the current settings.
fn section_mediums(section: &Section, preferences: &Preferences) -> Vec<Medium> {
    match section.source {
        SectionSource::Feed {
            novels_only: true, ..
        } => query::mediums(&preferences.content, Some(MediaKind::Novel)),
        _ => query::mediums(&preferences.content, None),
    }
}

/// The spotlight genre's id and display name.
fn spotlight<'a>(preferences: &Preferences, taxonomy: &'a Taxonomy) -> Result<Option<&'a Term>> {
    let Some(name) = preferences.spotlight_genre.as_deref() else {
        return Ok(None);
    };
    taxonomy
        .genres
        .iter()
        .find(|genre| genre.id == name || settings::same_name(&genre.name, name))
        .map(Some)
        .ok_or_else(unknown_filter_name)
}

/// One section page's first request, built before anything is sent.
struct PagePlan {
    section: &'static Section,
    page: i32,
    request: Request,
}

/// Plans a section's page. Returns `None` when the settings leave the section no media to show.
fn page_plan(
    section: &'static Section,
    preferences: &Preferences,
    page: i32,
) -> Result<Option<PagePlan>> {
    let blocked = blocked_tag_ids(preferences)?;
    let taxonomy = if matches!(section.source, SectionSource::GenreSpotlight) {
        Some(taxonomy()?)
    } else {
        None
    };
    let spotlight_genre = match taxonomy.as_deref() {
        Some(taxonomy) => spotlight(preferences, taxonomy)?,
        None => None,
    };
    page_plan_with(section, preferences, page, &blocked, spotlight_genre)
}

fn page_plan_with(
    section: &'static Section,
    preferences: &Preferences,
    page: i32,
    blocked: &[String],
    spotlight_genre: Option<&Term>,
) -> Result<Option<PagePlan>> {
    let mediums = section_mediums(section, preferences);
    if mediums.is_empty() {
        return Ok(None);
    }
    let content = &preferences.content;
    let url = match section.source {
        SectionSource::Feed { endpoint, .. } => {
            let offset = usize::try_from(page.max(1) - 1).unwrap_or(0) * PAGE_SIZE;
            query::feed_url(
                endpoint,
                offset,
                &mediums,
                content,
                blocked,
                preferences.period(section),
            )
        }
        SectionSource::Trending => {
            let filters = query::catalog_filters(content, &mediums, blocked);
            query::featured_url(page, filters, Sort::Trending)
        }
        SectionSource::GenreSpotlight => {
            let genre = spotlight_genre.ok_or_else(|| {
                Error::NeedsSetup("Set a spotlight genre in Atsumaru's settings.".into())
            })?;
            let mut filters = query::catalog_filters(content, &mediums, blocked);
            filters.push(query::genre_filter(&genre.id));
            query::search_url("", page, filters, Sort::Popularity)
        }
    };
    Ok(Some(PagePlan {
        section,
        page,
        request: get_request(&url),
    }))
}

/// A section page's first response: its entries, or a feed whose entries wait on a catalog lookup.
enum FirstPage {
    Ready(home::Loaded),
    Feed {
        has_next_page: bool,
        items: Vec<FeedItem>,
    },
}

fn first_page(
    section: &Section,
    page: i32,
    ceiling: Rating,
    response: Result<NetResponse>,
) -> Result<FirstPage> {
    let response = response?;
    match section.source {
        SectionSource::Feed { .. } => {
            let feed: FeedResponse = decode(response.status, &response.body)?;
            Ok(FirstPage::Feed {
                has_next_page: feed.items.len() == PAGE_SIZE,
                items: feed.items,
            })
        }
        SectionSource::Trending | SectionSource::GenreSpotlight => {
            Ok(FirstPage::Ready(search_loaded(&response, page, ceiling)?))
        }
    }
}

/// The catalog lookup that rates a feed's items, or `None` when the feed has none.
fn feed_lookup(items: &[FeedItem]) -> Option<Request> {
    if items.is_empty() {
        return None;
    }
    let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
    Some(get_request(&query::lookup_url(&ids)))
}

/// Loads the first page of each plan. The first requests go out together, then the feeds' catalog
/// lookups go out together, so each section doesn't add a round trip of its own. Results keep the
/// plans' order.
fn load_pages(preferences: &Preferences, plans: Vec<PagePlan>) -> Vec<Result<home::Loaded>> {
    let ceiling = preferences.content.max_rating;
    let (pages, requests): (Vec<(&'static Section, i32)>, Vec<Request>) = plans
        .into_iter()
        .map(|plan| ((plan.section, plan.page), plan.request))
        .unzip();
    let firsts: Vec<Result<FirstPage>> = pages
        .iter()
        .zip(Request::send_all(&requests))
        .map(|(&(section, page), response)| first_page(section, page, ceiling, response))
        .collect();
    let lookups: Vec<Request> = firsts
        .iter()
        .filter_map(|first| match first {
            Ok(FirstPage::Feed { items, .. }) => feed_lookup(items),
            _ => None,
        })
        .collect();
    let mut lookup_responses = Request::send_all(&lookups).into_iter();
    firsts
        .into_iter()
        .map(|first| -> Result<home::Loaded> {
            match first? {
                FirstPage::Ready(page) => Ok(page),
                FirstPage::Feed {
                    has_next_page,
                    items,
                } => {
                    let documents = if items.is_empty() {
                        Vec::new()
                    } else {
                        let response = lookup_responses
                            .next()
                            .expect("send_all returns one result per lookup");
                        lookup_documents(&response?)?
                    };
                    Ok(home::Loaded {
                        has_next_page,
                        items: rate_feed(items, &documents, &preferences.content),
                    })
                }
            }
        })
        .collect()
}

/// Feeds carry no content rating, so it comes from the catalog documents looked up for their ids.
/// The site already filters feeds by rating; entries outside the settings are dropped regardless.
fn rate_feed(
    items: Vec<FeedItem>,
    documents: &[SearchDocument],
    content: &ContentPreferences,
) -> Vec<home::Item> {
    let by_id: HashMap<&str, &SearchDocument> = documents
        .iter()
        .map(|document| (document.id.as_str(), document))
        .collect();
    items
        .into_iter()
        .filter_map(|item| {
            let rated = by_id.get(item.id.as_str()).copied();
            let site_rating = rated.and_then(|document| document.mb_content_rating.as_deref());
            let adult = item.is_adult.unwrap_or(false)
                || rated.and_then(|document| document.is_adult) == Some(true);
            if !feed_allows(site_rating.and_then(Rating::parse), adult, content) {
                return None;
            }
            let rating = content_rating(site_rating, adult, content.max_rating);
            let listed = Listed {
                cover: item.image.as_deref().and_then(links::image_url),
                status: rated.and_then(|document| document.status.clone()),
                authors: rated
                    .and_then(|document| document.authors.clone())
                    .filter(|authors| !authors.is_empty()),
                id: item.id,
                title: item.title,
                medium: item.medium,
                origin: item.origin,
                rating,
                extras: home::Extras {
                    score: item
                        .mb_rating
                        .or(rated.and_then(|document| document.mb_rating)),
                    ..Default::default()
                },
            };
            Some(listed.into_home())
        })
        .collect()
}

/// Whether a feed entry fits the content settings, as the search filters require.
fn feed_allows(rating: Option<Rating>, adult: bool, content: &ContentPreferences) -> bool {
    if content.adult_only {
        return adult;
    }
    if adult && content.max_rating < Rating::Pornographic {
        return false;
    }
    rating.is_none_or(|rating| rating <= content.max_rating)
}

/// Loads section pages together, then bounded detail lookups for featured titles and updates.
/// Genre shortcuts resolve their names only when opened, without a home taxonomy request.
fn home() -> Result<HomeLayout> {
    let preferences = preferences()?;
    let mut blocked: Option<Vec<String>> = None;
    let mut cached_taxonomy: Option<Rc<Taxonomy>> = None;
    let mut shown = Vec::new();
    let mut plans = Vec::new();
    // Planning stops at the first failure. That error is reported after the sections planned before
    // it, where a section-by-section walk would have stopped.
    let mut planning_error = None;
    for section in settings::SECTIONS {
        if !preferences.section_enabled(section) {
            continue;
        }
        let mediums = section_mediums(section, &preferences);
        if mediums.is_empty() {
            continue;
        }
        let spotlight_genre = match section.source {
            SectionSource::GenreSpotlight => {
                if preferences.spotlight_genre.is_none() {
                    continue;
                }
                let taxonomy = match &cached_taxonomy {
                    Some(taxonomy) => taxonomy,
                    None => match taxonomy() {
                        Ok(taxonomy) => cached_taxonomy.insert(taxonomy),
                        Err(error) => {
                            planning_error = Some(error);
                            break;
                        }
                    },
                };
                match spotlight(&preferences, taxonomy) {
                    Ok(Some(genre)) => Some(genre),
                    Ok(None) => continue,
                    Err(error) => {
                        planning_error = Some(error);
                        break;
                    }
                }
            }
            _ => None,
        };
        let title = match spotlight_genre {
            Some(genre) => format!("Spotlight: {}", genre.name),
            None => section.title.to_owned(),
        };
        let blocked = match &blocked {
            Some(ids) => ids.as_slice(),
            None => match blocked_tag_ids(&preferences) {
                Ok(ids) => blocked.insert(ids).as_slice(),
                Err(error) => {
                    planning_error = Some(in_section(error, &title));
                    break;
                }
            },
        };
        match page_plan_with(section, &preferences, 1, blocked, spotlight_genre) {
            Ok(Some(plan)) => {
                shown.push((section, title, mediums));
                plans.push(plan);
            }
            Ok(None) => {}
            Err(error) => {
                planning_error = Some(in_section(error, &title));
                break;
            }
        }
    }

    let pages = load_pages(&preferences, plans);
    let mut loaded = Vec::new();
    for ((section, title, _mediums), page) in shown.into_iter().zip(pages) {
        loaded.push((
            section,
            title.clone(),
            page.map_err(|error| in_section(error, &title))?,
        ));
    }
    if let Some(error) = planning_error {
        return Err(error);
    }
    let enrichment = enrich_home(&loaded, &preferences);
    let genres = enrichment
        .taxonomy
        .as_ref()
        .map_or(&[][..], |taxonomy| taxonomy.genres.as_slice());
    let mut components = Vec::new();
    let mut featured = None;
    for (section, title, page) in loaded {
        if section.id == "home_trending" {
            featured = home::featured(section, title, page.items, &enrichment.details, genres);
        } else {
            components.extend(home::shelf(section, title, page.items, &enrichment.updates));
        }
    }
    if let Some(featured) = featured {
        components.insert(0, featured);
    }
    if preferences.show_genres {
        components.extend(home::tiles(preferences.content.max_rating));
    }
    Ok(HomeLayout { components })
}

struct HomeEnrichment {
    details: HashMap<String, Series>,
    updates: HashMap<String, Vec<ito_rs::models::shelf::ShelfUpdate>>,
    taxonomy: Option<Rc<Taxonomy>>,
}

/// Decorative lookups are sent together and fail independently of their shelves.
fn enrich_home(
    pages: &[(&Section, String, home::Loaded)],
    preferences: &Preferences,
) -> HomeEnrichment {
    let mut result = HomeEnrichment {
        details: HashMap::new(),
        updates: HashMap::new(),
        taxonomy: TAXONOMY.with_borrow(Clone::clone),
    };
    let mut requests = Vec::new();
    let mut jobs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut update_ids = std::collections::HashSet::new();
    for (section, _, page) in pages {
        let featured = section.id == "home_trending";
        if !featured
            && !matches!(
                home::style(section),
                ito_rs::models::shelf::ShelfStyle::Updates
            )
        {
            continue;
        }
        let limit = if featured {
            home::FEATURED_LIMIT
        } else {
            home::UPDATE_LIMIT
        };
        for item in page.items.iter().take(limit) {
            let id = item.entry.key();
            if !featured {
                update_ids.insert(id);
            }
            if !seen.insert(id) {
                continue;
            }
            jobs.push(id.to_owned());
            requests.push(get_request(&format!(
                "{API}/manga/page?id={}",
                query::encode(id)
            )));
        }
    }
    for (id, response) in jobs.into_iter().zip(Request::send_all(&requests)) {
        let Ok(response) = response else {
            continue;
        };
        if let Ok(series) = decode::<SeriesResponse>(response.status, &response.body)
            && series.manga_page.id == id
        {
            result.details.insert(id, series.manga_page);
        }
    }
    for (id, series) in &mut result.details {
        if update_ids.contains(id.as_str()) {
            result.updates.insert(
                id.clone(),
                home::series_updates(series, &preferences.chapters),
            );
        }
    }
    result
}

fn listing(listing: &Listing, page: i32) -> Result<MediaPageResult> {
    if let Some(genre) = home::genre_id(&listing.id) {
        let preferences = preferences()?;
        let mediums = query::mediums(&preferences.content, None);
        if mediums.is_empty() {
            return Ok(empty_page());
        }
        let mut filters = query::catalog_filters(
            &preferences.content,
            &mediums,
            &blocked_tag_ids(&preferences)?,
        );
        let taxonomy = taxonomy()?;
        let genre = query::resolve(&[genre.to_owned()], &taxonomy.genres)
            .map_err(|_| unknown_filter_name())?;
        filters.push(query::genre_filter(&genre[0]));
        return search_page(
            &query::search_url("", page, filters, Sort::Popularity),
            page,
            preferences.content.max_rating,
        );
    }
    let section = settings::section(&listing.id)
        .ok_or_else(|| Error::NotFound("Atsumaru has no such list".into()))?;
    let preferences = preferences()?;
    match page_plan(section, &preferences, page)? {
        Some(plan) => load_pages(&preferences, vec![plan])
            .pop()
            .expect("load_pages returns one page per plan")
            .map(home::Loaded::into_page),
        None => Ok(empty_page()),
    }
}

/// Refreshes an entry, keeping its kind: entries saved before novels were supported stay
/// manga, and their refreshed chapters are marked as text.
fn update(mut entry: MediaEntry, details: bool, units: bool) -> Result<MediaEntry> {
    if !details && !units {
        return Ok(entry);
    }
    if matches!(entry, MediaEntry::Anime(_)) {
        return Err(Error::Unsupported);
    }
    let key = entry.key().to_owned();
    let mut series =
        get_json::<SeriesResponse>(&format!("{API}/manga/page?id={}", query::encode(&key)))?
            .manga_page;
    let novel = is_novel(series.medium.as_deref());
    let preferences = Preferences::load();

    let chapter_list = if units {
        let list: ChapterListResponse = get_json(&format!(
            "{API}/manga/allChapters?mangaId={}",
            query::encode(&key)
        ))?;
        let selected = chapters::select(list.chapters, &series.scanlators, &preferences.chapters);
        let locked = chapters::select_locked(
            std::mem::take(&mut series.locked_chapters),
            &selected,
            &series.scanlators,
            &preferences.chapters,
        );
        let mut chapters = selected
            .into_iter()
            .filter(|item| (1..=MAX_KEY_BYTES).contains(&item.id.len()))
            .map(|item| chapter(item, &key, &series.scanlators, novel))
            .collect::<Vec<_>>();
        chapters.extend(
            locked
                .into_iter()
                .filter_map(|item| locked_chapter(item, &series.scanlators, novel)),
        );
        chapters.sort_by(|a, b| {
            b.chapter
                .partial_cmp(&a.chapter)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Some((chapters, chapters::catalog(&preferences.chapters)))
    } else {
        None
    };

    let details = if details {
        let catalog = lookup(&[key.as_str()])?
            .into_iter()
            .find(|document| document.id == key);
        Some(Details::new(
            series,
            catalog.as_ref(),
            preferences.content.max_rating,
        ))
    } else {
        None
    };

    match &mut entry {
        MediaEntry::Manga(manga) => {
            if let Some(details) = details {
                manga.viewer = viewer(details.origin.as_deref());
                manga.status = manga_status(details.status.as_deref());
                manga.nsfw = nsfw(&details.rating);
                manga.content_rating = details.rating;
                manga.title = details.title;
                manga.description = details.description;
                manga.cover = details.cover;
                manga.url = Some(details.url);
                manga.authors = details.authors;
                manga.artist = details.artist;
                manga.tags = details.tags;
            }
            if let Some((chapters, catalog)) = chapter_list {
                manga.chapters = Some(chapters);
                manga.catalog = Some(catalog);
            }
        }
        MediaEntry::Novel(novel) => {
            if let Some(details) = details {
                novel.status = novel_status(details.status.as_deref());
                novel.nsfw = nsfw(&details.rating);
                novel.content_rating = novel_rating(&details.rating);
                novel.title = details.title;
                novel.description = details.description;
                novel.cover = details.cover;
                novel.url = Some(details.url);
                novel.authors = details.authors;
                novel.artist = details.artist;
                novel.tags = details.tags;
            }
            if let Some((chapters, catalog)) = chapter_list {
                novel.chapters = Some(chapters);
                novel.catalog = Some(catalog);
            }
        }
        MediaEntry::Anime(_) => return Err(Error::Unsupported),
    }
    Ok(entry)
}

struct Details {
    title: String,
    description: Option<String>,
    cover: Option<String>,
    url: String,
    status: Option<String>,
    origin: Option<String>,
    authors: Option<Vec<String>>,
    artist: Option<String>,
    tags: Option<Vec<String>>,
    rating: ContentRating,
}

impl Details {
    fn new(series: Series, catalog: Option<&SearchDocument>, ceiling: Rating) -> Self {
        let adult = series.is_adult.unwrap_or(false)
            || catalog.and_then(|document| document.is_adult) == Some(true);
        let rating = content_rating(
            catalog.and_then(|document| document.mb_content_rating.as_deref()),
            adult,
            ceiling,
        );
        let (artists, authors): (Vec<Creator>, Vec<Creator>) = series
            .authors
            .into_iter()
            .partition(|creator| creator.role.as_deref() == Some("Artist"));
        let names = |creators: Vec<Creator>| -> Vec<String> {
            creators.into_iter().map(|creator| creator.name).collect()
        };
        let artists = names(artists);
        let authors = names(authors);
        let tags = detail_tags(&series.genres, &series.tags, series.origin.as_deref());
        let description = detail_description(series.synopsis, series.other_names, &series.title);
        Details {
            url: links::series_url(&series.id, is_novel(series.medium.as_deref())),
            title: display_title(series.title, series.english_title, &series.id),
            description,
            cover: series
                .poster
                .and_then(|poster| poster.image)
                .as_deref()
                .and_then(links::image_url),
            status: series.status,
            origin: series.origin,
            authors: (!authors.is_empty()).then_some(authors),
            artist: (!artists.is_empty()).then(|| artists.join(", ")),
            tags: (!tags.is_empty()).then_some(tags),
            rating,
        }
    }
}

fn detail_tags(
    genres: &[models::Named],
    tags: &[models::Tag],
    origin: Option<&str>,
) -> Vec<String> {
    let mut result = Vec::new();
    if let Some(origin) = origin {
        result.push(origin.to_owned());
    }
    result.extend(genres.iter().map(|genre| genre.name.clone()));
    for tag in tags
        .iter()
        .filter(|tag| !tag.is_spoiler && matches!(tag.weight.as_deref(), Some("Defining" | "Core")))
    {
        if !result
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&tag.name))
        {
            result.push(tag.name.clone());
        }
    }
    result
}

fn detail_description(synopsis: Option<String>, names: Vec<String>, title: &str) -> Option<String> {
    let mut description = synopsis.unwrap_or_default().trim().replace("**", "");
    let mut alternatives: Vec<String> = Vec::new();
    for name in names {
        let name = name.trim();
        if !name.is_empty()
            && !name.eq_ignore_ascii_case(title)
            && !alternatives
                .iter()
                .any(|other| other.eq_ignore_ascii_case(name))
        {
            alternatives.push(name.to_owned());
        }
    }
    if !alternatives.is_empty() {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str("Alternative titles: ");
        description.push_str(&alternatives.join(" · "));
    }
    (!description.is_empty()).then_some(description)
}

fn chapter(item: ChapterItem, series: &str, groups: &[Scanlator], novel: bool) -> Chapter {
    // Group ids on a series page are scoped to that series: one group has a different id on
    // every series, so only its display name identifies it. Names outside the SDK's limits are
    // left unnamed rather than failing the whole list.
    let scanlator = item
        .scanlation_manga_id
        .as_deref()
        .and_then(|id| groups.iter().find(|group| group.id == id))
        .filter(|group| (1..=MAX_SCANLATOR_NAME_BYTES).contains(&group.name.len()))
        .map(|group| ito_rs::models::Scanlator::named(group.name.clone()));
    let kind = if novel {
        ContentKind::Text
    } else {
        ContentKind::Images
    };
    #[expect(
        clippy::cast_precision_loss,
        reason = "millisecond timestamps fit in f64 with sub-second precision"
    )]
    let date_updated = item
        .created_at
        .map(|millis| millis as f64 / 1000.0)
        .filter(|secs| secs.is_finite() && secs.abs() <= MAX_ABS_DATE);
    Chapter {
        url: Some(links::chapter_url(series, &item.id, novel)),
        title: item
            .title
            .filter(|title| !title.trim().is_empty() && title.len() <= MAX_TITLE_BYTES),
        chapter: item
            .number
            .filter(|number| number.is_finite() && number.abs() <= MAX_ABS_NUMBER),
        date_updated,
        scanlator,
        lang: Some("en".into()),
        ..Chapter::new(item.id, kind)
    }
}

fn locked_chapter(
    item: models::LockedChapter,
    groups: &[Scanlator],
    novel: bool,
) -> Option<Chapter> {
    let key = chapters::locked_key(&item)?;
    if key.len() > MAX_KEY_BYTES {
        return None;
    }
    let scanlator = item
        .scanlation_manga_id
        .as_deref()
        .and_then(|id| groups.iter().find(|group| group.id == id))
        .filter(|group| (1..=MAX_SCANLATOR_NAME_BYTES).contains(&group.name.len()))
        .map(|group| ito_rs::models::Scanlator::named(group.name.clone()));
    Some(Chapter {
        chapter: item
            .number
            .filter(|number| number.is_finite() && number.abs() <= MAX_ABS_NUMBER),
        title: item
            .title
            .filter(|title| !title.trim().is_empty() && title.len() <= MAX_TITLE_BYTES),
        url: item.url.filter(|url| {
            (url.starts_with("https://") || url.starts_with("http://")) && url.len() <= 4096
        }),
        paywalled: Some(true),
        scanlator,
        lang: Some("en".into()),
        ..Chapter::new(
            key,
            if novel {
                ContentKind::Text
            } else {
                ContentKind::Images
            },
        )
    })
}

fn page_entries(read: ReadChapterResponse) -> Result<Vec<Page>> {
    let mut images: Vec<String> = read
        .read_chapter
        .pages
        .into_iter()
        .map(|page| page.image)
        .collect();
    // Chapters uploaded as numbered files (`0.webp`, `1.webp`, …) come back scrambled: the API's
    // array order and `number` follow neither the files nor the strip, and only the file numbers do.
    // Those chapters are read in file-number order; any other naming keeps the API's order.
    if let Some(numbers) = file_numbers(&images) {
        let mut numbered: Vec<(u64, String)> = numbers.into_iter().zip(images).collect();
        numbered.sort_by_key(|(number, _)| *number);
        images = numbered.into_iter().map(|(_, image)| image).collect();
    }
    images
        .into_iter()
        .enumerate()
        .map(|(index, image)| {
            let url = links::image_url(&image).ok_or_else(|| {
                Error::Host("Atsumaru returned an unexpected image location".into())
            })?;
            Ok(page_at(index, PageContent::Url(url)))
        })
        .collect()
}

/// The number each image file is named with (`12.webp` is 12), when every page's file is named
/// with a distinct whole number. `None` for any other naming, such as content hashes.
fn file_numbers(images: &[String]) -> Option<Vec<u64>> {
    let mut seen = std::collections::HashSet::with_capacity(images.len());
    images
        .iter()
        .map(|image| {
            let name = image.rsplit('/').next()?.split(['?', '#']).next()?;
            let stem = name.split_once('.').map_or(name, |(stem, _)| stem);
            if stem.is_empty() || stem.len() > 9 || !stem.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            let number: u64 = stem.parse().ok()?;
            seen.insert(number).then_some(number)
        })
        .collect()
}

fn pages(entry: &MediaEntry, chapter: &Chapter) -> Result<Vec<Page>> {
    if chapter.paywalled == Some(true) || chapters::is_locked_key(&chapter.key) {
        return Err(Error::NotFound(
            "This chapter is locked on the original source and cannot be read on Atsumaru.".into(),
        ));
    }
    let pairs = [("mangaId", entry.key()), ("chapterId", &chapter.key)];
    let text = matches!(entry, MediaEntry::Novel(_)) || chapter.kind == ContentKind::Text;
    if !text {
        let read: ReadChapterResponse =
            get_json(&query::with_query(&format!("{API}/read/chapter"), &pairs))?;
        // Chapters of novels saved before novels were supported say images; the site answers
        // those with no pages, so they are read as text.
        if !read.read_chapter.pages.is_empty() {
            return page_entries(read);
        }
    }
    let read: NovelChapterResponse = get_json(&query::with_query(
        &format!("{API}/read/novelChapter"),
        &pairs,
    ))
    .map_err(|error| match error {
        // A comic chapter without pages is not a novel chapter either.
        Error::NotFound(_) | Error::Host(_) if !text => no_content(),
        other => other,
    })?;
    if read.read_novel_chapter.paragraphs.is_empty() {
        return Err(no_content());
    }
    Ok(read
        .read_novel_chapter
        .paragraphs
        .into_iter()
        .enumerate()
        .map(|(index, paragraph)| page_at(index, PageContent::Text(paragraph)))
        .collect())
}

/// Names the Discover section a failure came from, so it can be turned off in settings.
fn in_section(error: Error, title: &str) -> Error {
    match error {
        Error::NotFound(_) => Error::NotFound(format!(
            "Atsumaru's {title} section is unavailable; turn it off in the source settings"
        )),
        Error::Server(message) => Error::Server(format!("{title}: {message}")),
        other => other,
    }
}

fn no_content() -> Error {
    Error::NotFound("This Atsumaru chapter has no pages".into())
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

fn open_link(url: &str) -> Result<LinkValue> {
    let id = links::series_id(url).ok_or(Error::Unsupported)?;
    let ceiling = Preferences::load().content.max_rating;
    let document = lookup(&[id.as_str()])?
        .into_iter()
        .find(|document| document.id == id)
        .ok_or_else(|| Error::NotFound("Atsumaru has no such title".into()))?;
    match Listed::from_document(document, ceiling).into_entry() {
        MediaEntry::Novel(novel) => Ok(LinkValue::Novel(novel)),
        MediaEntry::Manga(manga) => Ok(LinkValue::Manga(manga)),
        MediaEntry::Anime(_) => Err(Error::Unsupported),
    }
}

/// Every genre and tag field, with the names entered that the site doesn't know.
fn check_filter_names() -> Result<String> {
    let taxonomy = taxonomy()?;
    let read = |key: &str| {
        settings::split_list(
            &ito_rs::defaults::get(key)
                .ok()
                .flatten()
                .unwrap_or_default(),
        )
    };
    let mut fields: Vec<(String, Vec<String>, &[Term])> = vec![
        (
            "Blocked tags · Any group".into(),
            read(settings::EXCLUDE_TAGS),
            &taxonomy.tags,
        ),
        (
            "Search · Required genres".into(),
            read(settings::INCLUDE_GENRES),
            &taxonomy.genres,
        ),
        (
            "Search · Excluded genres".into(),
            read(settings::EXCLUDE_GENRES),
            &taxonomy.genres,
        ),
        (
            "Search · Required tags".into(),
            read(settings::INCLUDE_TAGS),
            &taxonomy.tags,
        ),
        (
            "Discover · Spotlight genre".into(),
            read(settings::SPOTLIGHT_GENRE),
            &taxonomy.genres,
        ),
    ];
    fields.extend(settings::TAG_GROUPS.iter().map(|(id, group)| {
        (
            format!("Blocked tags · {group}"),
            read(id),
            taxonomy.tags.as_slice(),
        )
    }));
    // Rich search owns these fields now; obsolete saved search names are not diagnostics.
    fields.retain(|(label, _, _)| !controls::is_rich_host() || !label.starts_with("Search · "));
    Ok(filter_report(&fields))
}

fn filter_report(fields: &[(String, Vec<String>, &[Term])]) -> String {
    let mut checked = 0;
    let mut problems = Vec::new();
    for (label, names, terms) in fields {
        checked += names.len();
        let unknown: Vec<&str> = names
            .iter()
            .filter(|name| query::resolve(std::slice::from_ref(*name), terms).is_err())
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            problems.push(format!("{label}: {}", unknown.join(", ")));
        }
    }
    if problems.is_empty() {
        format!("All {checked} genre and tag names match the site.")
    } else {
        format!("Not found on the site — {}", problems.join("; "))
    }
}

impl SourceProvider for Atsumaru {
    const KINDS: &'static [MediaKind] = &[MediaKind::Manga, MediaKind::Novel];

    fn get_home() -> Result<HomeLayout> {
        home()
    }

    fn get_settings() -> Option<SettingsSchema> {
        Some(settings::schema())
    }

    fn get_settings_form() -> Result<ito_rs::controls::SettingsForm> {
        Ok(controls::settings_form())
    }

    fn get_search_capabilities(
        kind: Option<MediaKind>,
    ) -> Result<ito_rs::controls::SearchCapabilities> {
        controls::negotiate_rich_host();
        controls::capabilities(kind)
    }

    fn get_option_page(
        request: ito_rs::controls::OptionRequest,
    ) -> Result<ito_rs::controls::OptionPage> {
        controls::option_page(taxonomy()?.as_ref(), request)
    }

    fn get_search_suggestions(
        query: &str,
        kind: Option<MediaKind>,
    ) -> Result<Vec<ito_rs::controls::SearchSuggestion>> {
        if !matches!(kind, None | Some(MediaKind::Manga | MediaKind::Novel)) {
            return Err(Error::Unsupported);
        }
        if query.trim().chars().count() < 2 {
            return Ok(Vec::new());
        }
        let preferences = preferences()?;
        let mediums = query::mediums(&preferences.content, kind);
        if mediums.is_empty() {
            return Ok(Vec::new());
        }
        let filters = query::catalog_filters(
            &preferences.content,
            &mediums,
            &blocked_tag_ids(&preferences)?,
        );
        let response: SearchResponse = get_json(&query::suggestion_url(query, &filters))?;
        Ok(suggestions(response))
    }

    fn get_settings_actions() -> Result<Vec<SettingsAction>> {
        Ok(vec![SettingsAction {
            id: CHECK_FILTERS.into(),
            title: "Check filter names".into(),
            summary: Some("Look up every genre and tag name entered above on Atsumaru.".into()),
        }])
    }

    fn run_settings_action(action_id: &str) -> Result<String> {
        match action_id {
            CHECK_FILTERS => check_filter_names(),
            _ => Err(Error::Unsupported),
        }
    }

    fn validate_settings() -> Result<Vec<SettingIssue>> {
        Ok(Preferences::load().issues().to_vec())
    }

    fn get_listing(listing_ref: Listing, page: i32) -> Result<MediaPageResult> {
        listing(&listing_ref, page)
    }

    fn search(
        query: &str,
        page: i32,
        kind: Option<MediaKind>,
        filters: Vec<FilterItem>,
    ) -> Result<MediaPageResult> {
        search_catalog(query, page, kind, &filters)
    }

    fn get_media_update(
        entry: MediaEntry,
        needs_details: bool,
        needs_units: bool,
    ) -> Result<MediaEntry> {
        update(entry, needs_details, needs_units)
    }

    fn get_chapter_pages(entry: MediaEntry, chapter: Chapter) -> Result<Vec<Page>> {
        pages(&entry, &chapter)
    }

    fn handle_url(url: &str) -> Result<LinkValue> {
        open_link(url)
    }
}

ito_rs::export_plugin!(Atsumaru);

/// The site's filter spelling remains unchanged; only display labels are normalized.
fn display_format(origin: &str) -> &str {
    match origin {
        "Manwha" => "Manhwa",
        _ => origin,
    }
}

fn suggestions(response: SearchResponse) -> Vec<ito_rs::controls::SearchSuggestion> {
    let mut seen = std::collections::HashSet::new();
    response
        .hits
        .into_iter()
        .filter_map(|hit| {
            let document = hit.document;
            let title = display_title(document.title, document.english_title, &document.id);
            if title.chars().any(char::is_control) {
                return None;
            }
            let title = title.trim();
            let subtitle = if is_novel(document.medium.as_deref()) {
                Some("Novel".into())
            } else {
                document
                    .origin
                    .map(|origin| display_format(&origin).to_owned())
            };
            if title.is_empty()
                || title.len() > 256
                || subtitle
                    .as_deref()
                    .is_some_and(|text| text.chars().any(char::is_control))
                || !seen.insert(title.to_lowercase())
            {
                return None;
            }
            Some(ito_rs::controls::SearchSuggestion {
                query: title.to_owned(),
                subtitle,
            })
        })
        .take(8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratings_never_understate_adult_titles() {
        assert!(matches!(
            content_rating(Some("Safe"), true, Rating::Safe),
            ContentRating::Nsfw
        ));
        assert!(matches!(
            content_rating(Some("Erotica"), false, Rating::Safe),
            ContentRating::Nsfw
        ));
        assert!(matches!(
            content_rating(Some("Suggestive"), false, Rating::Pornographic),
            ContentRating::Suggestive
        ));
        // Unrated titles take what the settings allow, at most Suggestive.
        assert!(matches!(
            content_rating(None, false, Rating::Safe),
            ContentRating::Safe
        ));
        assert!(matches!(
            content_rating(None, false, Rating::Pornographic),
            ContentRating::Suggestive
        ));
    }

    #[test]
    fn responses_are_checked_before_decoding() {
        assert!(matches!(
            decode::<ChapterListResponse>(404, b"{}"),
            Err(Error::NotFound(_))
        ));
        assert!(matches!(
            decode::<ChapterListResponse>(503, b"{\"chapters\":[]}"),
            Err(Error::Server(_))
        ));
        assert!(matches!(
            decode::<ChapterListResponse>(200, b"{}"),
            Err(Error::Host(_))
        ));
        assert!(matches!(
            decode::<ChapterListResponse>(200, b"<html>"),
            Err(Error::Host(_))
        ));
        let list = decode::<ChapterListResponse>(200, br#"{"chapters":[{"id":"c","number":0}]}"#)
            .expect("valid list");
        assert_eq!(list.chapters[0].number, Some(0.0));
    }

    #[test]
    fn chapters_follow_the_series_medium() {
        let item = ChapterItem {
            id: "c 2".into(),
            scanlation_manga_id: Some("g".into()),
            number: Some(10.5),
            title: Some(" ".into()),
            created_at: Some(1_700_000_000_000),
            page_count: None,
        };
        let groups = [Scanlator {
            id: "g".into(),
            name: "Group".into(),
            score: None,
        }];
        let novel = chapter(item.clone(), "s", &groups, true);
        assert_eq!(novel.kind, ContentKind::Text);
        assert_eq!(novel.url.as_deref(), Some("https://atsu.moe/novel/s/c%202"));
        assert_eq!(novel.chapter, Some(10.5));
        assert_eq!(novel.title, None);
        assert_eq!(
            novel.scanlator,
            Some(ito_rs::models::Scanlator::named("Group"))
        );
        assert_eq!(novel.date_updated, Some(1_700_000_000.0));
        let comic = chapter(item, "s", &groups, false);
        assert_eq!(comic.kind, ContentKind::Images);
        assert_eq!(comic.url.as_deref(), Some("https://atsu.moe/read/s/c%202"));
    }

    #[test]
    fn group_and_title_lengths_follow_the_sdk_limits() {
        let item = |title: Option<String>| ChapterItem {
            id: "c".into(),
            scanlation_manga_id: Some("g".into()),
            number: Some(1.0),
            title,
            created_at: None,
            page_count: None,
        };
        let named = |name: &str| {
            let group = Scanlator {
                id: "g".into(),
                name: name.into(),
                score: None,
            };
            chapter(item(None), "s", &[group], false).scanlator
        };
        assert_eq!(named(""), None);
        assert_eq!(
            named(&"x".repeat(256)),
            Some(ito_rs::models::Scanlator::named("x".repeat(256)))
        );
        assert_eq!(named(&"x".repeat(257)), None);
        let titled = |title: String| chapter(item(Some(title)), "s", &[], false).title;
        assert_eq!(titled("t".repeat(1024)), Some("t".repeat(1024)));
        assert_eq!(titled("t".repeat(1025)), None);
    }

    #[test]
    fn saved_chapter_lists_pass_sdk_validation() {
        let series = decode::<SeriesResponse>(200, SERIES_PAGE.as_bytes()).expect("series page");
        let list =
            decode::<ChapterListResponse>(200, CHAPTER_LIST.as_bytes()).expect("chapter list");
        for alternatives in [
            settings::Alternatives::ShowAll,
            settings::Alternatives::HighestVoted,
        ] {
            let preferences = settings::ChapterPreferences {
                hidden_scanlators: Vec::new(),
                preferred_scanlators: Vec::new(),
                alternatives,
                show_locked: true,
            };
            let chapters: Vec<Chapter> = chapters::select(
                list.chapters.clone(),
                &series.manga_page.scanlators,
                &preferences,
            )
            .into_iter()
            .map(|item| chapter(item, "2VgNt", &series.manga_page.scanlators, false))
            .collect();
            ito_rs::catalog::validate_chapters(&chapters).expect("chapter list is valid");
        }
    }

    const SERIES_PAGE: &str = r#"{"mangaPage":{"id":"2VgNt","scanlators":[
  {"id": "cmm95e2pq001a0gp2lb5dv0uq", "name": "Gamma", "score": 9},
  {"id": "cmrsjj6s100002eqvm319u8nr", "name": "Thunder", "score": -9},
  {"id": "cmgzkynrz5nvxm191t8wd2zk5", "name": "Alpha", "score": 51}
]}}"#;

    const CHAPTER_LIST: &str = r#"{"chapters":[
  {"id": "prIIkU", "scanlationMangaId": "cmrsjj6s100002eqvm319u8nr", "number": 99, "title": "Chapter 99", "createdAt": 1788464782000, "pageCount": 17},
  {"id": "BPtAZy", "scanlationMangaId": "cmm95e2pq001a0gp2lb5dv0uq", "number": 99, "title": "Chapter 99", "createdAt": 1788489782074, "pageCount": 17},
  {"id": "SvDQF", "scanlationMangaId": "cmgzkynrz5nvxm191t8wd2zk5", "number": 99, "title": "Chapter 99", "createdAt": 1788912605804, "pageCount": 17},
  {"id": "CEWMEo", "scanlationMangaId": "cmrsjj6s100002eqvm319u8nr", "number": 98, "title": "Chapter 98", "createdAt": 1787322536369, "pageCount": 13},
  {"id": "MjnOZ2", "scanlationMangaId": "cmm95e2pq001a0gp2lb5dv0uq", "number": 98, "title": "Chapter 98", "createdAt": 1788489785990, "pageCount": 10},
  {"id": "1WJ3r", "scanlationMangaId": "cmgzkynrz5nvxm191t8wd2zk5", "number": 98, "title": "Chapter 98", "createdAt": 1786003615926, "pageCount": 10},
  {"id": "Jbss6Q", "scanlationMangaId": "cmrsjj6s100002eqvm319u8nr", "number": 93.2, "title": "Chapter 93.2", "createdAt": 1784516210347, "pageCount": 14},
  {"id": "kX7vfh", "scanlationMangaId": "cmm95e2pq001a0gp2lb5dv0uq", "number": 93.2, "title": "Chapter 93.2", "createdAt": 1772455173385, "pageCount": 14},
  {"id": "4PrwX-", "scanlationMangaId": "cmrsjj6s100002eqvm319u8nr", "number": 93.1, "title": "Chapter 93.1", "createdAt": 1784516225476, "pageCount": 14},
  {"id": "m0mCWe", "scanlationMangaId": "cmm95e2pq001a0gp2lb5dv0uq", "number": 93.1, "title": "Chapter 93.1", "createdAt": 1772455168452, "pageCount": 14},
  {"id": "j9CWYL", "scanlationMangaId": "cmrsjj6s100002eqvm319u8nr", "number": 1, "title": "Chapter 1", "createdAt": 1784515204929, "pageCount": 66},
  {"id": "vJly4Skj", "scanlationMangaId": "cmgzkynrz5nvxm191t8wd2zk5", "number": 1, "title": "Chapter 1", "createdAt": 1750510722753, "pageCount": 66},
  {"id": "mzO0tF", "scanlationMangaId": "cmm95e2pq001a0gp2lb5dv0uq", "number": 1, "title": "Chapter 1", "createdAt": 1772454072146, "pageCount": 66},
  {"id": "0S_52R", "scanlationMangaId": "cmrsjj6s100002eqvm319u8nr", "number": 0, "title": "Chapter 0", "createdAt": 1784515474040, "pageCount": 20}
]}"#;

    /// Keys identify uploads across refreshes, so the keys a saved page produces are pinned
    /// under show-all and under a collapsing preference.
    #[test]
    fn chapter_keys_are_stable() {
        let series = decode::<SeriesResponse>(200, SERIES_PAGE.as_bytes()).expect("series page");
        let list =
            decode::<ChapterListResponse>(200, CHAPTER_LIST.as_bytes()).expect("chapter list");
        let keys = |alternatives| {
            let preferences = settings::ChapterPreferences {
                hidden_scanlators: Vec::new(),
                preferred_scanlators: Vec::new(),
                alternatives,
                show_locked: true,
            };
            chapters::select(
                list.chapters.clone(),
                &series.manga_page.scanlators,
                &preferences,
            )
            .into_iter()
            .map(|item| chapter(item, "2VgNt", &series.manga_page.scanlators, false).key)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(settings::Alternatives::ShowAll),
            [
                "prIIkU", "BPtAZy", "SvDQF", "CEWMEo", "MjnOZ2", "1WJ3r", "Jbss6Q", "kX7vfh",
                "4PrwX-", "m0mCWe", "j9CWYL", "vJly4Skj", "mzO0tF", "0S_52R",
            ]
        );
        assert_eq!(
            keys(settings::Alternatives::HighestVoted),
            ["SvDQF", "1WJ3r", "kX7vfh", "m0mCWe", "vJly4Skj", "0S_52R"]
        );
    }

    #[test]
    fn filter_report_names_each_unknown_entry() {
        let genres = [Term {
            id: "g1".into(),
            name: "Action".into(),
            group: None,
        }];
        let fields: Vec<(String, Vec<String>, &[Term])> = vec![
            (
                "Required".into(),
                vec!["action".into(), "Actoin".into()],
                &genres,
            ),
            ("Excluded".into(), vec!["g1".into()], &genres),
        ];
        assert_eq!(
            filter_report(&fields),
            "Not found on the site — Required: Actoin"
        );
        let valid: Vec<(String, Vec<String>, &[Term])> =
            vec![("Required".into(), vec!["Action".into()], &genres)];
        assert_eq!(
            filter_report(&valid),
            "All 1 genre and tag names match the site."
        );
    }

    #[test]
    fn feed_entries_keep_their_medium() {
        let listed = |medium: &str| Listed {
            id: "s".into(),
            title: "T".into(),
            cover: None,
            medium: Some(medium.into()),
            origin: Some("Manga".into()),
            status: Some("Canceled".into()),
            authors: None,
            rating: ContentRating::Safe,
            extras: home::Extras::default(),
        };
        assert!(
            matches!(listed("Novel").into_entry(), MediaEntry::Novel(novel) if novel.url.as_deref() == Some("https://atsu.moe/novel/s"))
        );
        match listed("Comic").into_entry() {
            MediaEntry::Manga(manga) => {
                assert!(matches!(manga.viewer, Viewer::Rtl));
                assert!(matches!(manga.status, manga::Status::Cancelled));
            }
            _ => panic!("comic became another kind"),
        }
    }

    #[test]
    fn reading_mode_follows_origin() {
        assert!(matches!(viewer(Some("Manga")), Viewer::Rtl));
        for origin in [
            Some("Manwha"),
            Some("Manhua"),
            Some("OEL"),
            Some("Other"),
            None,
        ] {
            assert!(matches!(viewer(origin), Viewer::Webtoon), "{origin:?}");
        }
    }

    #[test]
    fn feeds_drop_entries_outside_the_content_settings() {
        let content = |rating: &str, adult_only: &str| {
            let values = [("maximum_rating", rating), ("adult_only", adult_only)];
            Preferences::parse(|key| {
                values
                    .iter()
                    .find(|(stored, _)| *stored == key)
                    .map(|(_, value)| (*value).to_owned())
            })
            .content
        };
        let safe = content("Safe", "false");
        assert!(feed_allows(Some(Rating::Safe), false, &safe));
        assert!(feed_allows(None, false, &safe));
        assert!(!feed_allows(Some(Rating::Suggestive), false, &safe));
        assert!(!feed_allows(Some(Rating::Safe), true, &safe));
        let explicit = content("Pornographic", "false");
        assert!(feed_allows(Some(Rating::Pornographic), true, &explicit));
        let adult_only = content("Pornographic", "true");
        assert!(!feed_allows(Some(Rating::Erotica), false, &adult_only));
        assert!(feed_allows(None, true, &adult_only));
    }

    #[test]
    fn titles_fall_back_to_english_then_id() {
        assert_eq!(
            display_title(" ".into(), Some("English".into()), "id"),
            "English"
        );
        assert_eq!(
            display_title(String::new(), Some(String::new()), "id"),
            "id"
        );
        assert_eq!(display_title("Title".into(), None, "id"), "Title");
    }

    #[test]
    fn pages_keep_api_array_order_for_unnumbered_files() {
        let payload = br#"{"readChapter":{"pages":[
            {"image":"/static/pages/c/first.webp","number":2},
            {"image":"/static/pages/c/second.webp","number":0},
            {"image":"/static/pages/c/third.webp"},
            {"image":"/static/pages/c/fourth.webp","number":null}
        ]}}"#;
        let read = decode::<ReadChapterResponse>(200, payload).expect("valid page list");
        let pages = page_entries(read).expect("valid pages");
        assert_eq!(pages.len(), 4);
        let urls: Vec<(i32, &str)> = pages
            .iter()
            .map(|page| match &page.content {
                PageContent::Url(url) => (page.index, url.as_str()),
                _ => panic!("expected image URL"),
            })
            .collect();
        assert_eq!(
            urls,
            [
                (0, "https://cdn.atsu.moe/static/pages/c/first.webp"),
                (1, "https://cdn.atsu.moe/static/pages/c/second.webp"),
                (2, "https://cdn.atsu.moe/static/pages/c/third.webp"),
                (3, "https://cdn.atsu.moe/static/pages/c/fourth.webp"),
            ]
        );
    }

    /// Numbered files come back scrambled (seen on "Return of the Namgung Clan's Granddaughter"
    /// chapter 32: `103.webp`, `68.webp`, `97.webp`, …); they are read in file-number order.
    #[test]
    fn numbered_files_are_read_in_file_number_order() {
        let payload = br#"{"readChapter":{"pages":[
            {"image":"/static/pages/s/c/10.webp","number":0},
            {"image":"/static/pages/s/c/2.webp","number":1},
            {"image":"/static/pages/s/c/0.webp","number":2},
            {"image":"/static/pages/s/c/1.webp","number":3}
        ]}}"#;
        let read = decode::<ReadChapterResponse>(200, payload).expect("valid page list");
        let urls: Vec<String> = page_entries(read)
            .expect("valid pages")
            .into_iter()
            .map(|page| match page.content {
                PageContent::Url(url) => url,
                _ => panic!("expected image URL"),
            })
            .collect();
        assert_eq!(
            urls,
            [
                "https://cdn.atsu.moe/static/pages/s/c/0.webp",
                "https://cdn.atsu.moe/static/pages/s/c/1.webp",
                "https://cdn.atsu.moe/static/pages/s/c/2.webp",
                "https://cdn.atsu.moe/static/pages/s/c/10.webp",
            ]
        );
    }

    #[test]
    fn file_numbers_need_every_page_distinctly_numbered() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| format!("/static/pages/s/c/{name}"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            file_numbers(&names(&["3.webp", "1.avif", "2.jpg"])),
            Some(vec![3, 1, 2])
        );
        assert_eq!(
            file_numbers(&names(&["3.webp", "61ab16aa05cdf457.avif"])),
            None
        );
        assert_eq!(file_numbers(&names(&["1.webp", "1.png"])), None);
        assert_eq!(file_numbers(&names(&["01a.webp"])), None);
        assert_eq!(file_numbers(&names(&["9999999999.webp"])), None);
    }

    #[test]
    fn chapter_drops_out_of_range_numbers_and_dates() {
        let item = ChapterItem {
            id: "c1".into(),
            scanlation_manga_id: None,
            number: Some(1e12),
            title: None,
            created_at: Some(200_000_000_000_000),
            page_count: None,
        };
        let converted = chapter(item, "s", &[], false);
        assert_eq!(converted.chapter, None);
        assert_eq!(converted.date_updated, None);
        ito_rs::catalog::validate_chapters(&[converted]).expect("bounded chapter is valid");
    }
    #[test]
    fn source_metadata_deduplicates_alternative_titles_and_excludes_spoiler_tags() {
        let tags = serde_json::from_str::<SeriesResponse>(r#"{"mangaPage":{"id":"dTj5","title":"Damn Reincarnation 2","type":"Manwha","synopsis":"**Reincarnated** warrior.","otherNames":["Damn Reincarnation 2","Bireomeogeul Hwansaeng 2","bireomeogeul hwansaeng 2"],"genres":[{"name":"Action"}],"tags":[{"name":"Magic","weight":"Defining","isSpoiler":false},{"name":"Action","weight":"Core","isSpoiler":false},{"name":"Secret","weight":"Core","isSpoiler":true},{"name":"Minor","weight":"Incidental","isSpoiler":false}]}}"#).unwrap();
        let details = Details::new(tags.manga_page, None, Rating::Safe);
        assert_eq!(
            details.description.as_deref(),
            Some("Reincarnated warrior.\n\nAlternative titles: Bireomeogeul Hwansaeng 2")
        );
        assert_eq!(details.tags.unwrap(), ["Manwha", "Action", "Magic"]);
    }

    #[test]
    fn title_suggestions_deduplicate_comics_and_novels_and_validate() {
        let response = serde_json::from_str::<SearchResponse>(r#"{"found":3,"hits":[{"document":{"id":"one","title":"Solo Leveling","type":"Manwha","medium":"Comic"}},{"document":{"id":"two","title":"Solo Leveling","medium":"Novel"}},{"document":{"id":"three","title":"Solo Leveling: Ragnarok","medium":"Novel"}}]}"#).unwrap();
        let values = suggestions(response);
        assert_eq!(values.len(), 2);
        assert_eq!(values[1].subtitle.as_deref(), Some("Novel"));
        ito_rs::controls::validate_suggestions(&values).unwrap();
    }

    #[test]
    fn locked_chapters_validate_without_network_or_fake_upload_date() {
        let item = serde_json::from_str::<models::LockedChapter>(r#"{"scanlationMangaId":"vortex","title":"Chapter 13","number":13,"url":"https://vortexscans.org/series/talker/chapter-13","unlocksAt":1796457248901}"#).unwrap();
        let chapter = locked_chapter(item, &[], false).unwrap();
        assert_eq!(chapter.key, "locked:vortex:13");
        assert_eq!(chapter.paywalled, Some(true));
        assert_eq!(chapter.date_updated, None);
        ito_rs::catalog::validate_chapters(&[chapter]).unwrap();
    }
    #[test]
    fn malformed_suggestions_do_not_discard_valid_results() {
        let response = serde_json::from_str::<SearchResponse>(
            r#"{"found":4,"hits":[{"document":{"id":"bad-title","title":"Bad\nTitle"}},{"document":{"id":"bad-subtitle","title":"Same","type":"Bad\tFormat"}},{"document":{"id":"valid","title":"Same","type":"Manwha"}},{"document":{"id":"edge","title":"\nTrailing"}}]}"#,
        ).unwrap();
        let values = suggestions(response);
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].query, "Same");
        assert_eq!(values[0].subtitle.as_deref(), Some("Manhwa"));
        ito_rs::controls::validate_suggestions(&values).unwrap();
    }
}
