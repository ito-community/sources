use ito_rs::{
    Error, Result,
    controls::{SearchCapabilities, SearchSuggestion, SettingsForm},
    export_anime_plugin,
    models::{
        FilterItem, HomeLayout, LinkValue, Listing,
        anime::{Anime, Episode, PageResult, Video},
    },
    net::Request,
    provider::AnimeProvider,
};

mod cards;
mod dom;
mod home;
mod megaplay;
mod player_key;
mod search;
mod series;
mod settings;
mod site;

pub struct AnikotoProvider;

const BASE_URL: &str = site::ORIGIN;

/// A server listed on an episode page: its quality label and the id its ajax request names.
struct Server {
    /// The audio type and server name, shown after the resolution in the quality name.
    label: String,
    link_id: String,
}

impl AnimeProvider for AnikotoProvider {
    fn get_home() -> Result<HomeLayout> {
        home::home()
    }

    fn get_anime_list(listing: Listing, page: i32) -> Result<PageResult> {
        search::listing(&listing.id, page)
    }

    fn get_search_anime_list(
        query: &str,
        page: i32,
        filters: Vec<FilterItem>,
    ) -> Result<PageResult> {
        search::search(query, page, &filters)
    }

    fn get_anime_update(anime: Anime, needs_details: bool, needs_episodes: bool) -> Result<Anime> {
        series::update(anime, needs_details, needs_episodes)
    }

    fn get_search_capabilities() -> Result<SearchCapabilities> {
        search::capabilities()
    }
    fn get_search_suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
        search::suggestions(query)
    }
    fn get_settings_form() -> Result<SettingsForm> {
        Ok(settings::form())
    }

    fn get_video_list(_anime: Anime, episode: Episode) -> Result<Vec<Video>> {
        let data_ids = episode.key;
        if data_ids.is_empty() {
            ito_rs::host::print("Video list: Episode key (data-ids) is empty");
            return Err(Error::Unsupported);
        }

        let list_url = format!("{}/ajax/server/list?servers={}", BASE_URL, data_ids);

        let list_res = Request::get(&list_url)
            .header("X-Requested-With", "XMLHttpRequest")
            .send()?;

        if list_res.status != 200 {
            ito_rs::host::print(&format!(
                "Video list: Server list returned status {}",
                list_res.status
            ));
            return Err(Error::Unsupported);
        }

        let list_json: serde_json::Value =
            serde_json::from_slice(&list_res.body).map_err(|_| Error::Unsupported)?;
        let html_str = list_json
            .get("result")
            .and_then(|r| r.as_str())
            .unwrap_or_default();

        let document = scraper::Html::parse_fragment(html_str);
        let mut servers = Vec::new();
        for node in document.select(&dom::selector(".servers .type")) {
            let audio = dom::attr(node, "data-type").unwrap_or("");
            let audio_label = match audio.to_ascii_lowercase().as_str() {
                "sub" => "SUB",
                "hsub" => "Hard SUB",
                "dub" => "DUB",
                _ => audio,
            };
            for server in node.select(&dom::selector("li[data-link-id]")) {
                if let Some(link_id) = dom::attr(server, "data-link-id").filter(|s| !s.is_empty()) {
                    servers.push(Server {
                        label: format!("{} {}", audio_label, dom::text(server)),
                        link_id: link_id.to_owned(),
                    });
                }
            }
        }
        let audio = settings::preferred_audio()?.to_ascii_uppercase();
        servers.sort_by_key(|server| !server.label.starts_with(&audio));

        // The servers move through the chain together: each stage sends one request per server that
        // reached it, and a server that fails a stage is skipped, as it was before.
        let ajax_requests: Vec<Request> = servers
            .iter()
            .map(|server| {
                let mut request =
                    Request::get(format!("{}/ajax/server?get={}", BASE_URL, server.link_id));
                request.header("X-Requested-With", "XMLHttpRequest");
                request
            })
            .collect();
        let mut embeds = Vec::new();
        for (server, result) in servers.into_iter().zip(Request::send_all(&ajax_requests)) {
            if let Ok(ajax_res) = result
                && ajax_res.status == 200
                && let Ok(json) = serde_json::from_slice::<serde_json::Value>(&ajax_res.body)
                && let Some(embed_url) = json
                    .get("result")
                    .and_then(|r| r.get("url"))
                    .and_then(|u| u.as_str())
            {
                embeds.push((server.label, embed_url.to_string()));
            }
        }

        let embed_requests: Vec<Request> = embeds
            .iter()
            .map(|(_, embed_url)| megaplay::embed_request(embed_url, BASE_URL))
            .collect();
        let mut sources = Vec::new();
        for ((label, embed_url), result) in
            embeds.into_iter().zip(Request::send_all(&embed_requests))
        {
            if let Ok(embed) = result
                && let Some(api_url) = megaplay::sources_url(&embed_url, &embed)
            {
                let embed_html = String::from_utf8_lossy(&embed.body).into_owned();
                sources.push((label, embed_url, embed_html, api_url));
            }
        }

        let sources_requests: Vec<Request> = sources
            .iter()
            .map(|(_, embed_url, _, api_url)| megaplay::sources_request(api_url, embed_url))
            .collect();
        let mut streams = Vec::new();
        let mut key_error = None;
        for ((label, embed_url, embed_html, _), result) in sources
            .into_iter()
            .zip(Request::send_all(&sources_requests))
        {
            if let Ok(response) = result {
                match megaplay::stream(&embed_url, &embed_html, &response, &megaplay::fetch_scripts)
                {
                    Ok(stream) => streams.push((label, stream)),
                    Err(megaplay::Skipped::Key(error)) => {
                        ito_rs::host::print(&format!("MegaPlay: {error}"));
                        key_error = Some(error);
                    }
                    Err(megaplay::Skipped::Response) => {}
                }
            }
        }
        // Servers without a stream are skipped, but when the key is why none played, say so.
        if streams.is_empty()
            && let Some(error) = key_error
        {
            return Err(error);
        }

        // Every caption track of every stream goes out together, in stream order.
        let caption_requests: Vec<Request> = streams
            .iter()
            .flat_map(|(_, stream)| stream.caption_requests())
            .collect();
        let mut captions = Request::send_all(&caption_requests).into_iter();
        let mut videos = Vec::new();
        for (label, stream) in streams {
            let mut video = stream.into_video(&mut captions);
            video.quality = format!("{} {}", video.quality, label);
            videos.push(video);
        }
        Ok(videos)
    }

    fn handle_url(url: &str) -> Result<LinkValue> {
        let key = site::slug_from_href(url).ok_or(Error::Unsupported)?;
        Ok(LinkValue::Anime(cards::empty(key, String::new())))
    }
}

export_anime_plugin!(AnikotoProvider);
