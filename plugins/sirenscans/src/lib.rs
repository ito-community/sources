//! Siren Scans: comics (manga, manhwa, manhua, mangatoon) and text novels.

mod cards;
mod chapter;
mod entry;
mod home;
mod http;
mod search;
mod series;
mod settings;
mod tags;
mod util;

use ito_rs::Result;
use ito_rs::controls::{SearchCapabilities, SearchSuggestion, SettingsForm};
use ito_rs::models::{
    Chapter, FilterItem, HomeLayout, Listing, MediaEntry, MediaKind, MediaPageResult, Page,
};
use ito_rs::provider::SourceProvider;

/// The Siren Scans source.
#[derive(Debug)]
pub struct SirenScans;

impl SourceProvider for SirenScans {
    const KINDS: &'static [MediaKind] = &[MediaKind::Manga, MediaKind::Novel];

    fn get_home() -> Result<HomeLayout> {
        home::home()
    }

    fn get_listing(listing: Listing, page: i32) -> Result<MediaPageResult> {
        search::listing(&listing.id, page)
    }

    fn search(
        query: &str,
        page: i32,
        kind: Option<MediaKind>,
        filters: Vec<FilterItem>,
    ) -> Result<MediaPageResult> {
        search::search(query, page, kind, &filters)
    }

    fn get_media_update(
        entry: MediaEntry,
        _needs_details: bool,
        needs_units: bool,
    ) -> Result<MediaEntry> {
        series::media_update(entry, needs_units)
    }

    fn get_chapter_pages(_entry: MediaEntry, chapter: Chapter) -> Result<Vec<Page>> {
        chapter::pages(&chapter)
    }

    fn get_search_capabilities(_kind: Option<MediaKind>) -> Result<SearchCapabilities> {
        Ok(search::capabilities())
    }

    fn get_search_suggestions(
        query: &str,
        kind: Option<MediaKind>,
    ) -> Result<Vec<SearchSuggestion>> {
        search::suggestions(query, kind)
    }

    fn get_settings_form() -> Result<SettingsForm> {
        Ok(settings::form())
    }

    fn get_image_origins() -> Result<Vec<String>> {
        Ok(vec![http::CDN_ORIGIN.to_owned()])
    }
}

ito_rs::export_plugin!(SirenScans);
