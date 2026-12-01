use super::*;
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SearchCapabilities,
    SearchSuggestion,
};
use ito_rs::models::featured::{Featured, FeaturedChip, FeaturedItem};
use ito_rs::models::shelf::{Shelf, ShelfItem, ShelfStyle, ShelfUpdate, Tile};
use ito_rs::models::{HomeComponent, HomeComponentValue, LinkValue, MediaEntry};
use std::collections::HashSet;

const SORTS: &[(&str, &str)] = &[
    ("date", "Last Updated"),
    ("rank-top", "Rank"),
    ("rating-score-top", "Rating"),
    ("review", "Reviews"),
    ("comment", "Comments"),
    ("bookmark", "Bookmarks"),
    ("today-view", "Today Views"),
    ("monthly-view", "Monthly Views"),
    ("total-view", "Total Views"),
    ("chapter-count-most", "Chapter Count"),
    ("abc", "Title A–Z"),
    ("cba", "Title Z–A"),
];
const CHAPTERS: &[(&str, &str)] = &[
    ("1,49", "Under 50"),
    ("50,100", "50–100"),
    ("100,200", "100–200"),
    ("200,500", "200–500"),
    ("500,1000", "500–1000"),
    ("1001,1000000", "Over 1000"),
];

pub fn text(node: &Node, selector: &str) -> Result<Option<String>> {
    node.select(selector)?
        .first()
        .map(|n| n.text().map(|t| t.trim().to_string()))
        .transpose()
}
fn attr(node: &Node, selector: &str, name: &str) -> Result<Option<String>> {
    node.select(selector)?
        .first()
        .map(|n| n.attr(name))
        .transpose()
        .map(Option::flatten)
}
fn absolute(path: &str) -> String {
    if path.starts_with("https://") || path.starts_with("http://") {
        path.into()
    } else {
        format!("{BASE_URL}/{}", path.trim_start_matches('/'))
    }
}
pub fn status(s: &str) -> NovelStatus {
    match s.trim() {
        "Ongoing" => NovelStatus::Ongoing,
        "Completed" => NovelStatus::Completed,
        _ => NovelStatus::Unknown,
    }
}
fn novel(node: &Node) -> Result<Option<Novel>> {
    let Some(href) = attr(node, "a[href*=/book/]", "href")? else {
        return Ok(None);
    };
    let Some(key) = book_key(&href) else {
        return Ok(None);
    };
    let title = text(node, ".novel-title, h2.title")?
        .filter(|s| !s.is_empty())
        .or(attr(node, "a[title]", "title")?)
        .unwrap_or_default();
    if title.is_empty() {
        return Ok(None);
    }
    let cover = attr(node, "img", "data-src")?
        .or(attr(node, "img", "src")?)
        .filter(|s| !s.starts_with("data:"))
        .map(|s| absolute(&s));
    let tags = node
        .select(".categories .scroll span")?
        .iter()
        .map(Node::text)
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(Novel {
        key: key.into(),
        title,
        authors: None,
        artist: None,
        description: None,
        tags: (!tags.is_empty()).then_some(tags),
        cover,
        url: Some(absolute(&href)),
        status: status(&text(node, ".status")?.unwrap_or_default()),
        content_rating: ContentRating::Safe,
        nsfw: 0,
        chapters: None,
        catalog: None,
    }))
}
fn rating(node: &Node) -> Result<Option<f64>> {
    let value = attr(node, "[data-rating]", "data-rating")?
        .or(text(node, ".badge._br")?)
        .and_then(|t| t.parse::<f64>().ok());
    Ok(value.and_then(scale_rating))
}
/// A star rating on the 0–5 scale, returned on the /10 scale the app shows. Other values are dropped.
fn scale_rating(stars: f64) -> Option<f64> {
    Some(stars).filter(|v| (0.0..=5.0).contains(v)).map(|v| v * 2.0)
}
fn cards(root: &Node, selector: &str) -> Result<Vec<ShelfItem>> {
    cards_at(root, selector, None)
}
fn cards_at(root: &Node, selector: &str, now: Option<f64>) -> Result<Vec<ShelfItem>> {
    let mut positions = std::collections::HashMap::new();
    let mut out: Vec<ShelfItem> = Vec::new();
    for node in root.select(selector)? {
        let Some(novel) = novel(&node)? else { continue };
        let mut item = ShelfItem::new(MediaEntry::Novel(novel));
        if let Some(rating) = rating(&node)? {
            item = item.rating(rating);
        }
        if let Some(caption) = text(&node, ".novel-stats")? {
            item = item.caption(caption);
        }
        if let Some(title) = text(&node, ".chapter-title")? {
            let mut update = ShelfUpdate::new().title(chapter_title(&title).unwrap_or(title));
            if let Some(number) = attr(&node, "a[href*=/chapter-]", "href")?.and_then(|s| {
                s.rsplit("chapter-")
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
            }) {
                update = update.number(number);
            }
            if let Some(now) = now
                && let Some(date) = text(&node, ".novel-stats span")?
                    .and_then(|value| crate::time::relative(&value, now))
            {
                update = update.date(date);
            }
            item = item.update(update);
        }
        if let Some(index) = positions.get(item.entry.key()).copied() {
            merge_updates(&mut out[index], item.updates);
        } else {
            positions.insert(item.entry.key().to_owned(), out.len());
            out.push(item);
        }
    }
    Ok(out)
}

fn merge_updates(item: &mut ShelfItem, updates: Vec<ShelfUpdate>) {
    for update in updates {
        if item.updates.len() == 4 {
            break;
        }
        if !item
            .updates
            .iter()
            .any(|existing| existing.number == update.number && existing.title == update.title)
        {
            item.updates.push(update);
        }
    }
}
fn page(root: &Node, selector: &str) -> Result<PageResult> {
    let entries = cards(root, selector)?
        .into_iter()
        .filter_map(|item| match item.entry {
            MediaEntry::Novel(n) => Some(n),
            _ => None,
        })
        .collect();
    Ok(PageResult {
        entries,
        has_next_page: !root.select("a[rel=next]")?.is_empty(),
    })
}
fn target(id: &str, name: &str) -> Listing {
    Listing {
        id: id.into(),
        name: name.into(),
        kind: 0,
    }
}
fn shelf(
    title: &str,
    style: ShelfStyle,
    mut items: Vec<ShelfItem>,
    listing: Option<Listing>,
) -> Option<HomeComponent> {
    items.truncate(50);
    if items.is_empty() {
        return None;
    }
    if style == ShelfStyle::Ranked {
        for (index, item) in items.iter_mut().enumerate() {
            if item.rank.is_none() {
                item.rank = Some(index as i32 + 1);
            }
        }
    }
    let mut shelf = Shelf::new(style, items);
    shelf.listing = listing;
    Some(HomeComponent {
        title: Some(title.into()),
        subtitle: None,
        value: HomeComponentValue::Shelf(shelf),
    })
}
fn featured_item(novel: Novel, rating: Option<f64>, genres: Vec<String>) -> FeaturedItem {
    let summary = novel.description.clone();
    let mut item = FeaturedItem::new(MediaEntry::Novel(novel));
    if let Some(summary) = summary {
        item = item.summary(summary);
    }
    if let Some(rating) = rating {
        item = item.chip(FeaturedChip::rating(rating, 10.0));
    }
    for genre in genres {
        item = item.chip(FeaturedChip::genre(genre));
    }
    item
}

fn take_featured(shelf: &mut Shelf) -> Vec<ShelfItem> {
    shelf.items.drain(..shelf.items.len().min(4)).collect()
}

/// The novel key in a `/book/<key>/...` link.
fn book_key(href: &str) -> Option<&str> {
    href.split("/book/")
        .nth(1)
        .and_then(|p| p.split('/').next())
        .filter(|s| !s.is_empty())
}
/// Index and text of the first `<name ...>` opening tag at or after `from`, through its `>`.
fn find_open<'a>(html: &'a str, name: &str, from: usize) -> Option<(usize, &'a str)> {
    let needle = format!("<{name}");
    let mut at = from;
    loop {
        let start = at + html[at..].find(&needle)?;
        let next = html[start + needle.len()..].chars().next();
        if next.is_some_and(|c| c.is_whitespace() || c == '>' || c == '/') {
            let end = start + html[start..].find('>')?;
            return Some((start, &html[start..=end]));
        }
        at = start + needle.len();
    }
}
/// The value of attribute `name` in an opening tag; the name must start a whole attribute.
fn attr_value<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let mut from = 0;
    while let Some(offset) = tag[from..].find(&needle) {
        let at = from + offset;
        if tag[..at].chars().last().is_some_and(char::is_whitespace) {
            let value = at + needle.len();
            let end = value + tag[value..].find('"')?;
            return Some(&tag[value..end]);
        }
        from = at + needle.len();
    }
    None
}
fn has_class(tag: &str, class: &str) -> bool {
    attr_value(tag, "class").is_some_and(|classes| classes.split_whitespace().any(|c| c == class))
}
/// Every `<name>` opening tag in `html` that satisfies `pred`, with its start index.
fn tags_where<'a>(html: &'a str, name: &str, pred: impl Fn(&str) -> bool) -> Vec<(usize, &'a str)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some((start, tag)) = find_open(html, name, at) {
        if pred(tag) {
            found.push((start, tag));
        }
        at = start + tag.len();
    }
    found
}
/// The inner HTML of the element whose opening tag starts at `start`, and the index past its close tag.
fn element_at<'a>(html: &'a str, name: &str, start: usize) -> Option<(&'a str, usize)> {
    let open_end = start + html[start..].find('>')? + 1;
    let close = format!("</{name}>");
    let mut depth = 1usize;
    let mut at = open_end;
    loop {
        let close_at = at + html[at..].find(&close)?;
        match find_open(html, name, at) {
            Some((open_at, tag)) if open_at < close_at => {
                depth += 1;
                at = open_at + tag.len();
            }
            _ => {
                depth -= 1;
                if depth == 0 {
                    return Some((&html[open_end..close_at], close_at + close.len()));
                }
                at = close_at + close.len();
            }
        }
    }
}
/// Visible text of an HTML fragment: tags dropped, entities decoded, whitespace trimmed.
fn clean_text(fragment: &str) -> String {
    let mut plain = String::new();
    let mut in_tag = false;
    for c in fragment.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => plain.push(c),
            _ => {}
        }
    }
    decode_entities(&plain).trim().to_owned()
}
/// Text of the first `<name>` element whose opening tag satisfies `pred`.
fn element_text(html: &str, name: &str, pred: impl Fn(&str) -> bool) -> Option<String> {
    let (start, _) = tags_where(html, name, pred).into_iter().next()?;
    element_at(html, name, start).map(|(inner, _)| clean_text(inner))
}
/// The cards of a rank block, first occurrence per key. Each card keeps its star rating when it has one.
fn rank_items(block: &str) -> Vec<ShelfItem> {
    let mut seen = HashSet::new();
    tags_where(block, "li", |tag| has_class(tag, "novel-item"))
        .into_iter()
        .filter_map(|(start, _)| element_at(block, "li", start))
        .filter_map(|(card, _)| rank_novel(card).map(|novel| (novel, rank_rating(card))))
        .filter(|(novel, _)| seen.insert(novel.key.clone()))
        .map(|(novel, rating)| {
            let item = ShelfItem::new(MediaEntry::Novel(novel));
            match rating {
                Some(rating) => item.rating(rating),
                None => item,
            }
        })
        .collect()
}
/// A rank card's star rating on the /10 scale, from `data-rating` on its 0–5 star scale.
fn rank_rating(card: &str) -> Option<f64> {
    let (_, star) = tags_where(card, "span", |tag| attr_value(tag, "data-rating").is_some())
        .into_iter()
        .next()?;
    scale_rating(attr_value(star, "data-rating")?.parse::<f64>().ok()?)
}
/// One ranked card. The book link supplies the key, title and URL; the first image supplies the cover.
/// Rank cards carry no caption or tags in the saved markup, so none are read.
fn rank_novel(card: &str) -> Option<Novel> {
    let (_, link) = tags_where(card, "a", |tag| {
        attr_value(tag, "href").is_some_and(|href| href.contains("/book/"))
    })
    .into_iter()
    .next()?;
    let href = attr_value(link, "href")?;
    let key = book_key(href)?;
    let title = attr_value(link, "title")
        .map(decode_entities)
        .filter(|title| !title.is_empty())?;
    let cover = tags_where(card, "img", |_| true)
        .into_iter()
        .next()
        .and_then(|(_, img)| attr_value(img, "data-src").or(attr_value(img, "src")))
        .filter(|src| !src.starts_with("data:"))
        .map(absolute);
    Some(Novel {
        key: key.into(),
        title,
        authors: None,
        artist: None,
        description: None,
        tags: None,
        cover,
        url: Some(absolute(href)),
        status: NovelStatus::Unknown,
        content_rating: ContentRating::Safe,
        nsfw: 0,
        chapters: None,
        catalog: None,
    })
}
/// One rank block on the home page: its heading and its novels, in site order.
struct RankBlock {
    name: String,
    items: Vec<ShelfItem>,
}
/// The rank blocks inside `#popular-novel-section`.
fn rank_blocks(html: &str) -> Vec<RankBlock> {
    let Some((section_at, _)) = tags_where(html, "div", |tag| {
        attr_value(tag, "id") == Some("popular-novel-section")
    })
    .into_iter()
    .next() else {
        return Vec::new();
    };
    let Some((section, _)) = element_at(html, "div", section_at) else {
        return Vec::new();
    };
    tags_where(section, "div", |tag| has_class(tag, "rank-container"))
        .into_iter()
        .filter_map(|(start, _)| element_at(section, "div", start))
        .map(|(block, _)| RankBlock {
            name: element_text(block, "h3", |_| true).unwrap_or_default(),
            items: rank_items(block),
        })
        .collect()
}
/// Appends the home page's ranking shelves. Pure text scanning, so it runs without the host HTML parser.
fn append_ranking_shelves(html: &str, components: &mut Vec<HomeComponent>) {
    for block in rank_blocks(html) {
        let id = match block.name.as_str() {
            "Most Read" => Some("most-read"),
            "User Rated" => Some("ratings"),
            _ => None,
        };
        let items = block.items;
        if let Some(component) = shelf(
            &block.name,
            ShelfStyle::Ranked,
            items,
            id.map(|id| target(id, &block.name)),
        ) {
            components.push(component);
        }
    }
}

fn promote_most_read(components: &mut Vec<HomeComponent>) -> Result<()> {
    let Some(shelf) = components.iter_mut().find_map(|component| {
        if component.title.as_deref() == Some("Most Read")
            && let HomeComponentValue::Shelf(shelf) = &mut component.value
        {
            return Some(shelf);
        }
        None
    }) else {
        return Ok(());
    };
    let listing = shelf.listing.clone();
    let promoted = take_featured(shelf);
    if promoted.is_empty() {
        return Ok(());
    }
    // The site's first four Most Read entries lead the source. Portrait covers
    // stay covers; the site has neither landscape artwork nor an autoplay hero.
    let requests: Vec<_> = promoted
        .iter()
        .filter_map(|item| match &item.entry {
            MediaEntry::Novel(novel) => {
                Some(Request::get(format!("{BASE_URL}/book/{}", novel.key)))
            }
            _ => None,
        })
        .collect();
    let mut featured = Vec::with_capacity(promoted.len());
    for (item, response) in promoted.into_iter().zip(Request::send_all(&requests)) {
        let MediaEntry::Novel(mut novel) = item.entry else {
            continue;
        };
        let mut score = item.rating;
        let mut genres = Vec::new();
        if let Ok(body) = response.and_then(success_body) {
            let page = Node::new(&body);
            novel.description = attr(&page, "meta[itemprop=description]", "content")?
                .map(|summary| summary.trim().to_string())
                .filter(|summary| !summary.is_empty());
            novel.status = status(
                &text(&page, ".header-stats .completed, .header-stats .ongoing")?
                    .unwrap_or_default(),
            );
            let authors = page
                .select(".author a")?
                .iter()
                .map(|node| node.text().map(|value| value.trim().to_string()))
                .collect::<Result<Vec<_>>>()?;
            if !authors.is_empty() {
                novel.authors = Some(authors);
            }
            genres = page
                .select(".categories ul li a")?
                .iter()
                .map(|node| node.text().map(|value| value.trim().to_string()))
                .collect::<Result<Vec<_>>>()?;
            if !genres.is_empty() {
                novel.tags = Some(genres.clone());
            }
            score = rating(&page)?.or(score);
        }
        featured.push(featured_item(novel, score, genres));
    }
    let mut featured = Featured::new(featured);
    featured.listing = listing;
    components.retain(|component| !matches!(&component.value, HomeComponentValue::Shelf(shelf) if shelf.items.is_empty()));
    components.insert(
        0,
        HomeComponent {
            title: Some("Most Read".into()),
            subtitle: None,
            value: HomeComponentValue::Featured(featured),
        },
    );
    Ok(())
}

pub fn home() -> Result<HomeLayout> {
    let mut responses = Request::send_all(&[
        Request::get(format!("{BASE_URL}/home")),
        Request::get(format!("{BASE_URL}/latest-release-novels")),
    ])
    .into_iter();
    let home_body = success_body(
        responses
            .next()
            .ok_or_else(|| Error::Host("Missing home response".into()))??,
    )?;
    let home = Node::new(&home_body);
    let latest_response = responses
        .next()
        .ok_or_else(|| Error::Host("Missing updates response".into()))??;
    let now = header(&latest_response, "date").and_then(|date| crate::time::http_date(&date));
    let latest = Node::new(&success_body(latest_response)?);
    let mut components = Vec::new();
    // Site order is retained inside each section.
    for section in home.select("article#index > section")? {
        let Some(title) = text(&section, ".section-header h3")? else {
            continue;
        };
        if title == "Ranking" {
            continue;
        }
        let listing = match title.as_str() {
            "Latest Novels" => Some(target("new", &title)),
            "Completed Stories" => Some(target("completed", &title)),
            _ => None,
        };
        let mut items = cards(&section, "li.novel-item")?;
        if title == "Completed Stories" {
            for item in &mut items {
                if let MediaEntry::Novel(n) = &mut item.entry {
                    n.status = NovelStatus::Completed;
                }
            }
        }
        if let Some(c) = shelf(&title, ShelfStyle::Posters, items, listing) {
            components.push(c);
        }
    }
    append_ranking_shelves(&String::from_utf8_lossy(&home_body), &mut components);
    promote_most_read(&mut components)?;
    let updates = cards_at(
        &latest,
        "#latest-updates .novel-list.chapters > li.novel-item",
        now,
    )?;
    if let Some(c) = shelf(
        "Latest Chapters",
        ShelfStyle::Updates,
        updates,
        Some(target("updates", "Latest Chapters")),
    ) {
        components.insert(1.min(components.len()), c);
    }
    let rankings = [
        ("overall-ranking", "Overall Ranking"),
        ("ratings", "Top Rated"),
        ("most-read", "Most Read"),
        ("most-lib", "Most Collected"),
        ("most-review", "Most Reviewed"),
        ("most-comment", "Most Commented"),
    ]
    .into_iter()
    .map(|(id, name)| Tile::new(name, LinkValue::Listing(target(id, name))))
    .collect();
    components.push(HomeComponent {
        title: Some("Rankings".into()),
        subtitle: None,
        value: HomeComponentValue::Tiles(rankings),
    });
    // Genre destinations are observed on the browse page and fetched only when selected.
    let genres = genres();
    for chunk in genres.chunks(40) {
        components.push(HomeComponent {
            title: Some("Genres".into()),
            subtitle: None,
            value: HomeComponentValue::Tiles(
                chunk
                    .iter()
                    .map(|(id, name)| {
                        Tile::new(
                            *name,
                            LinkValue::Listing(target(&format!("genre:{id}"), name)),
                        )
                    })
                    .collect(),
            ),
        });
    }
    Ok(HomeLayout { components })
}
pub fn listing(id: &str, page_number: i32) -> Result<PageResult> {
    let page_number = page_number.max(1);
    let path = match id {
        "overall-ranking" => "/ranking".into(),
        "ratings" | "most-read" | "most-lib" | "most-review" | "most-comment" => {
            format!("/ranking/{id}")
        }
        "updates" => format!("/latest-release-novels?page={page_number}"),
        "new" => format!("/genre-all/sort-new/status-all/all-novel?page={page_number}"),
        "completed" => {
            format!("/genre-all/sort-popular/status-completed/all-novel?page={page_number}")
        }
        _ => {
            let genre = id
                .strip_prefix("genre:")
                .filter(|id| genres().iter().any(|(known, _)| known == id))
                .ok_or_else(|| Error::NotFound("Unknown Novel Fire listing".into()))?;
            format!("/genre-{genre}/sort-popular/status-all/all-novel?page={page_number}")
        }
    };
    if path.starts_with("/ranking") && page_number > 1 {
        return Ok(PageResult {
            entries: Vec::new(),
            has_next_page: false,
        });
    }
    let root = fetch_page(&absolute(&path))?;
    page(
        &root,
        if path.starts_with("/ranking") {
            ".rank-novels > li.novel-item"
        } else {
            "main .novel-list > li.novel-item"
        },
    )
}
fn choices(options: &[(&str, &str)]) -> OptionSource {
    OptionSource::inline(
        options
            .iter()
            .map(|(v, l)| ChoiceOption::new(*v, *l))
            .collect(),
    )
}
pub fn capabilities() -> SearchCapabilities {
    SearchCapabilities {
        flags: SearchCapabilities::BROWSE | SearchCapabilities::SUGGESTIONS,
        sort: Some(Control::select(
            "sort",
            "Sort",
            choices(SORTS),
            Some("date".into()),
        )),
        sections: vec![
            ControlSection::new("filters", "Browse filters")
                .summary("Advanced filters apply to browsing without a title query.")
                .control(Control::select(
                    "status",
                    "Status",
                    choices(&[("1", "Completed"), ("0", "Ongoing")]),
                    None,
                ))
                .control(Control::multi_select(
                    "countries",
                    "Original language",
                    choices(&[("1", "Chinese"), ("3", "Japanese"), ("4", "English")]),
                    vec![],
                ))
                .control(Control::multi_select(
                    "genres",
                    "Genres",
                    choices(GENRE_IDS),
                    vec![],
                ))
                .control(Control::select(
                    "genre_mode",
                    "Match genres",
                    choices(&[("and", "All"), ("or", "Any"), ("exclude", "Exclude")]),
                    Some("and".into()),
                ))
                .control(Control::select(
                    "chapters",
                    "Chapters",
                    choices(CHAPTERS),
                    None,
                ))
                .control(Control::select(
                    "rating",
                    "Rating (out of 5)",
                    choices(&[("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5")]),
                    None,
                ))
                .control(Control::select(
                    "rating_mode",
                    "Rating comparison",
                    choices(&[("min", "At least"), ("max", "At most")]),
                    Some("min".into()),
                ))
                .control(
                    Control::multi_select(
                        "tags",
                        "Tags",
                        OptionSource::searchable_catalog("tags"),
                        vec![],
                    )
                    .summary("Type at least four characters to find tags."),
                )
                .control(Control::select(
                    "tag_mode",
                    "Match tags",
                    choices(&[("and", "All"), ("or", "Any")]),
                    Some("and".into()),
                ))
                .control(Control::multi_select(
                    "excluded_tags",
                    "Exclude tags",
                    OptionSource::searchable_catalog("tags"),
                    vec![],
                )),
        ],
    }
}
/// Search-in scopes the site offers.
const SEARCH_SCOPES: [&str; 3] = ["title", "author", "both"];
const GENRE_MODES: [&str; 3] = ["and", "or", "exclude"];
const RATING_MODES: [&str; 2] = ["min", "max"];
const RATINGS: [&str; 5] = ["1", "2", "3", "4", "5"];
const STATUSES: [&str; 2] = ["1", "0"];
const TAG_MODES: [&str; 2] = ["and", "or"];
/// The chosen option when it is one the site offers; `default` when the control is unset.
fn checked<'a>(
    value: Option<&'a str>,
    default: &'a str,
    valid: impl Fn(&str) -> bool,
) -> Result<&'a str> {
    match value {
        None => Ok(default),
        Some(value) if valid(value) => Ok(value),
        Some(_) => Err(Error::Host("invalid novel fire search filter".into())),
    }
}
/// The search scope for a saved `search_in` value; anything the site does not offer means `title`.
fn scope_or_default(saved: Option<&str>) -> &'static str {
    SEARCH_SCOPES
        .into_iter()
        .find(|scope| Some(*scope) == saved)
        .unwrap_or("title")
}
fn search_scope() -> Result<&'static str> {
    let settings = ControlValues::settings(&settings_form());
    Ok(scope_or_default(settings.select("search_in")?))
}
fn query_path(query: &str, page: i32, scope: &str) -> String {
    format!(
        "/search?keyword={}&page={}&type={}",
        encode(query.trim()),
        page.max(1),
        encode(scope)
    )
}
fn search_path(query: &str, page: i32, filters: &[FilterItem]) -> Result<String> {
    if !query.trim().is_empty() {
        return Ok(query_path(query, page, "title"));
    }
    let values = ControlValues::search(&capabilities(), filters)?;
    let genre_mode = checked(values.select("genre_mode")?, "and", |v| {
        GENRE_MODES.contains(&v)
    })?;
    let chapters = checked(values.select("chapters")?, "0", |v| {
        CHAPTERS.iter().any(|(key, _)| *key == v)
    })?;
    let rating_mode = checked(values.select("rating_mode")?, "min", |v| {
        RATING_MODES.contains(&v)
    })?;
    let rating = checked(values.select("rating")?, "0", |v| RATINGS.contains(&v))?;
    let status = checked(values.select("status")?, "-1", |v| STATUSES.contains(&v))?;
    let sort = checked(values.select("sort")?, "date", |v| {
        SORTS.iter().any(|(key, _)| *key == v)
    })?;
    let tag_mode = checked(values.select("tag_mode")?, "and", |v| TAG_MODES.contains(&v))?;
    let mut path = format!(
        "/search-adv?ctgcon={}&totalchapter={}&ratcon={}&rating={}&status={}&sort={}&page={}",
        encode(genre_mode),
        encode(chapters),
        encode(rating_mode),
        encode(rating),
        encode(status),
        encode(sort),
        page.max(1)
    );
    for (control, param) in [("countries", "country_id"), ("genres", "categories")] {
        for value in values.multi_select(control)? {
            path.push_str(&format!("&{param}%5B%5D={}", encode(value)));
        }
    }
    path.push_str(&format!("&tagcon={}", encode(tag_mode)));
    for (control, param) in [("tags", "tags"), ("excluded_tags", "tags_excluded")] {
        for value in values.multi_select(control)? {
            let id = crate::tags::id(value)
                .ok_or_else(|| Error::Host("Invalid Novel Fire tag selection".into()))?;
            path.push_str(&format!("&{param}%5B%5D={}", encode(id)));
        }
    }
    Ok(path)
}
pub fn search(query: &str, page_number: i32, filters: &[FilterItem]) -> Result<PageResult> {
    let path = if query.trim().is_empty() {
        search_path(query, page_number, filters)?
    } else {
        query_path(query, page_number, search_scope()?)
    };
    let root = fetch_page(&absolute(&path))?;
    page(
        &root,
        if query.trim().is_empty() {
            "#adv-result-novels .novel-list > li.novel-item"
        } else {
            "#latest-updates .novel-list.chapters > li.novel-item"
        },
    )
}
#[derive(Deserialize)]
struct LiveSearch {
    data: Vec<LiveItem>,
}
#[derive(Deserialize)]
struct LiveItem {
    title: String,
    total_chapter: u32,
}
fn parse_suggestions(body: &[u8]) -> Result<Vec<SearchSuggestion>> {
    let data: LiveSearch = serde_json::from_slice(body)
        .map_err(|_| Error::Host("Novel Fire returned invalid search suggestions".into()))?;
    let mut seen = HashSet::new();
    Ok(data
        .data
        .into_iter()
        .filter(|n| !n.title.is_empty() && n.title.len() <= 256 && seen.insert(n.title.clone()))
        .take(5)
        .map(|n| SearchSuggestion {
            query: decode_entities(&n.title),
            subtitle: Some(format!("{} chapters", n.total_chapter)),
        })
        .collect())
}
pub fn suggestions(query: &str) -> Result<Vec<SearchSuggestion>> {
    let Some(path) = suggestion_path(query, search_scope()?) else {
        return Ok(vec![]);
    };
    parse_suggestions(&success_body(
        Request::get(format!("{BASE_URL}{path}")).send()?,
    )?)
}
/// The live-suggestion path for a query, or `None` when none should be asked: queries under three
/// characters, and author-only search, where a title suggestion would become an author query.
fn suggestion_path(query: &str, scope: &str) -> Option<String> {
    let query = query.trim();
    if query.chars().count() < 3 || scope == "author" {
        return None;
    }
    Some(format!(
        "/ajax/searchLive?keyword={}&type={}",
        encode(query),
        encode(scope)
    ))
}
pub fn encode(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    out
}
pub fn chapter_title(title: &str) -> Option<String> {
    let title = title.trim();
    let rest = title
        .strip_prefix("Chapter ")
        .map(|s| {
            s.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
                .trim_start_matches([' ', ':', '-'])
        })
        .unwrap_or(title);
    // Some imported titles repeat their original number after the site's chapter number.
    let rest = rest
        .split_once(':')
        .filter(|(prefix, _)| prefix.trim().chars().all(|c| c.is_ascii_digit()))
        .map_or(rest, |(_, tail)| tail.trim());
    (!rest.is_empty()).then(|| rest.to_string())
}
fn genres() -> Vec<(&'static str, &'static str)> {
    GENRE_SLUGS
        .iter()
        .zip(GENRE_IDS)
        .map(|(slug, (_, name))| (*slug, *name))
        .collect()
}
const GENRE_IDS: &[(&str, &str)] = &[
    ("3", "Action"),
    ("28", "Adult"),
    ("4", "Adventure"),
    ("46", "Anime"),
    ("47", "Arts"),
    ("5", "Comedy"),
    ("24", "Drama"),
    ("44", "Eastern"),
    ("26", "Ecchi"),
    ("48", "Fan-fiction"),
    ("6", "Fantasy"),
    ("19", "Game"),
    ("25", "Gender Bender"),
    ("7", "Harem"),
    ("12", "Historical"),
    ("37", "Horror"),
    ("49", "Isekai"),
    ("2", "Josei"),
    ("45", "Lgbt+"),
    ("50", "Magic"),
    ("51", "Magical realism"),
    ("52", "Manhua"),
    ("15", "Martial Arts"),
    ("8", "Mature"),
    ("34", "Mecha"),
    ("53", "Military"),
    ("54", "Modern life"),
    ("55", "Movies"),
    ("16", "Mystery"),
    ("64", "Other"),
    ("9", "Psychological"),
    ("56", "Realistic fiction"),
    ("43", "Reincarnation"),
    ("1", "Romance"),
    ("21", "School Life"),
    ("20", "Sci-fi"),
    ("10", "Seinen"),
    ("38", "Shoujo"),
    ("57", "Shoujo ai"),
    ("17", "Shounen"),
    ("39", "Shounen Ai"),
    ("13", "Slice of Life"),
    ("29", "Smut"),
    ("42", "Sports"),
    ("18", "Supernatural"),
    ("58", "System"),
    ("32", "Tragedy"),
    ("63", "Urban"),
    ("59", "Urban life"),
    ("60", "Video games"),
    ("61", "War"),
    ("31", "Wuxia"),
    ("23", "Xianxia"),
    ("22", "Xuanhuan"),
    ("14", "Yaoi"),
    ("62", "Yuri"),
];
const GENRE_SLUGS: &[&str] = &[
    "action",
    "adult",
    "adventure",
    "anime",
    "arts",
    "comedy",
    "drama",
    "eastern",
    "ecchi",
    "fan-fiction",
    "fantasy",
    "game",
    "gender-bender",
    "harem",
    "historical",
    "horror",
    "isekai",
    "josei",
    "lgbt",
    "magic",
    "magical-realism",
    "manhua",
    "martial-arts",
    "mature",
    "mecha",
    "military",
    "modern-life",
    "movies",
    "mystery",
    "other",
    "psychological",
    "realistic-fiction",
    "reincarnation",
    "romance",
    "school-life",
    "sci-fi",
    "seinen",
    "shoujo",
    "shoujo-ai",
    "shounen",
    "shounen-ai",
    "slice-of-life",
    "smut",
    "sports",
    "supernatural",
    "system",
    "tragedy",
    "urban",
    "urban-life",
    "video-games",
    "war",
    "wuxia",
    "xianxia",
    "xuanhuan",
    "yaoi",
    "yuri",
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imported_titles_keep_colons_and_titles_without_colons() {
        assert_eq!(
            chapter_title("Chapter 1 - Crimson").as_deref(),
            Some("Crimson")
        );
        assert_eq!(
            chapter_title("Chapter 418 - 227: Transportation Complete! Forging the Stone Claws!")
                .as_deref(),
            Some("Transportation Complete! Forging the Stone Claws!")
        );
        assert_eq!(
            chapter_title("Chapter 176: When a Supporting Character Goes Off Script").as_deref(),
            Some("When a Supporting Character Goes Off Script")
        );
        assert_eq!(
            chapter_title("Chapter 2 - 2: Let's see: explain").as_deref(),
            Some("Let's see: explain")
        );
    }
    #[test]
    fn browse_always_sends_required_server_parameters_and_encodes_ranges() {
        ito_rs::controls::validate_capabilities(&capabilities()).unwrap();
        let filters = vec![FilterItem {
            type_name: "select".into(),
            name: "chapters".into(),
            value: ito_rs::models::FilterValue::String("500,1000".into()),
        }];
        let path = search_path("", 2, &filters).unwrap();
        assert!(path.contains(
            "ctgcon=and&totalchapter=500%2C1000&ratcon=min&rating=0&status=-1&sort=date&page=2"
        ));
        assert_eq!(
            search_path("A & B", 3, &filters).unwrap(),
            "/search?keyword=A%20%26%20B&page=3&type=title"
        );
    }

    #[test]
    fn search_filters_reject_values_outside_the_site_choices() {
        for (name, value) in [
            ("sort", "date&x=1"),
            ("status", "2"),
            ("rating", "9"),
            ("rating_mode", "avg"),
            ("genre_mode", "and&tagcon=or"),
            ("tag_mode", "xor"),
            ("chapters", "1&x=y"),
        ] {
            let filters = [FilterItem {
                type_name: "select".into(),
                name: name.into(),
                value: ito_rs::models::FilterValue::String(value.into()),
            }];
            assert!(search_path("", 1, &filters).is_err(), "{name}={value}");
        }
    }
    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(
            query_path("a&b=c#é", 1, "title"),
            "/search?keyword=a%26b%3Dc%23%C3%A9&page=1&type=title"
        );
    }
    #[test]
    fn search_in_falls_back_to_title_for_unknown_scopes() {
        assert_eq!(scope_or_default(Some("author")), "author");
        assert_eq!(scope_or_default(Some("title&x=1")), "title");
        assert_eq!(scope_or_default(None), "title");
    }
    #[test]
    fn author_only_search_asks_for_no_title_suggestions() {
        assert_eq!(suggestion_path("Shadow Slave", "author"), None);
        assert_eq!(
            suggestion_path("Shadow Slave", "both").as_deref(),
            Some("/ajax/searchLive?keyword=Shadow%20Slave&type=both")
        );
        assert_eq!(suggestion_path("ab", "title"), None);
    }
    #[test]
    fn suggestions_decode_titles_and_bound_results() {
        let json=br#"{"data":[{"title":"A &amp; B","total_chapter":10},{"title":"A &amp; B","total_chapter":10}]}"#;
        let out = parse_suggestions(json).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].query, "A & B");
        ito_rs::controls::validate_suggestions(&out).unwrap();
    }

    #[test]
    fn repeated_update_rows_merge_without_duplicate_chapters_and_cap_at_four() {
        let chapter = chapter_from_row(
            Some("/book/shadow-slave/chapter-1".into()),
            "Chapter 1 - 1: Nightmare Begins",
            Some("1"),
        );
        let novel = Novel {
            key: "shadow-slave".into(),
            title: "Shadow Slave".into(),
            authors: None,
            artist: None,
            description: None,
            tags: None,
            cover: None,
            url: None,
            status: NovelStatus::Unknown,
            content_rating: ContentRating::Safe,
            nsfw: 0,
            chapters: Some(vec![chapter]),
            catalog: None,
        };
        let mut item = ShelfItem::new(MediaEntry::Novel(novel));
        merge_updates(
            &mut item,
            vec![
                ShelfUpdate::new().number(4.0),
                ShelfUpdate::new().number(4.0),
                ShelfUpdate::new().number(3.0),
            ],
        );
        merge_updates(
            &mut item,
            vec![
                ShelfUpdate::new().number(2.0),
                ShelfUpdate::new().number(1.0),
                ShelfUpdate::new().number(0.0),
            ],
        );
        assert_eq!(
            item.updates
                .iter()
                .filter_map(|u| u.number)
                .collect::<Vec<_>>(),
            vec![4.0, 3.0, 2.0, 1.0]
        );
        let component = shelf(
            "Latest Chapters",
            ShelfStyle::Updates,
            vec![item],
            Some(target("updates", "Latest Chapters")),
        )
        .unwrap();
        ito_rs::catalog::validate_home(&HomeLayout {
            components: vec![component],
        })
        .unwrap();
    }

    #[test]
    fn featured_promotion_preserves_original_rank_and_metadata() {
        let novel = Novel {
            key: "shadow-slave".into(),
            title: "Shadow Slave".into(),
            authors: None,
            artist: None,
            description: Some(
                "Growing up in poverty, Sunny never expected anything good from life.".into(),
            ),
            tags: Some(vec!["Action".into()]),
            cover: Some("https://novelfire.net/server-1/shadow-slave.jpg".into()),
            url: Some("https://novelfire.net/book/shadow-slave".into()),
            status: NovelStatus::Ongoing,
            content_rating: ContentRating::Safe,
            nsfw: 0,
            chapters: None,
            catalog: None,
        };
        let mut shelf = Shelf::new(
            ShelfStyle::Ranked,
            (1..=6)
                .map(|rank| {
                    let mut entry = novel.clone();
                    entry.key = format!("entry-{rank}");
                    ShelfItem::new(MediaEntry::Novel(entry)).rank(rank)
                })
                .collect(),
        );
        let selected = take_featured(&mut shelf);
        assert_eq!(
            selected
                .iter()
                .filter_map(|item| item.rank)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(
            shelf
                .items
                .iter()
                .filter_map(|item| item.rank)
                .collect::<Vec<_>>(),
            vec![5, 6]
        );
        assert!(!selected.iter().any(|featured| {
            shelf
                .items
                .iter()
                .any(|item| item.entry.key() == featured.entry.key())
        }));
        let item = featured_item(novel, Some(9.0), vec!["Action".into()]);
        assert_eq!(item.chips[0].number, Some(9.0));
        assert!(item.banner.is_none());
        assert!(
            item.summary
                .as_deref()
                .is_some_and(|value| value.starts_with("Growing up in poverty"))
        );
        let featured = Featured::new(vec![item]).listing(target("most-read", "Most Read"));
        assert!(featured.auto_advance.is_none());
        ito_rs::catalog::validate_home(&HomeLayout {
            components: vec![HomeComponent {
                title: None,
                subtitle: None,
                value: HomeComponentValue::Featured(featured),
            }],
        })
        .unwrap();
    }

    #[test]
    fn home_ranking_outside_index_article_builds_valid_featured_from_unenriched_cards() {
        let home = r#"<article id="index"></article><section><div id="popular-novel-section"><div class="rank-container"><h3><span>Most Read</span></h3><ul><li class="novel-item"><a title="Shadow Slave" href="/book/shadow-slave" class="item-cover"><img data-src="/server-1/shadow-slave.jpg"></a><h4 class="novel-title"><a title="Shadow Slave" href="/book/shadow-slave">Shadow Slave</a></h4></li><li class="novel-item"><a title="Reverend Insanity" href="/book/reverend-insanity" class="item-cover"><img data-src="/server-1/reverend-insanity.jpg"></a><h4 class="novel-title"><a title="Reverend Insanity" href="/book/reverend-insanity">Reverend Insanity</a></h4></li></ul></div></div></section>"#;
        let mut components = Vec::new();
        append_ranking_shelves(home, &mut components);
        assert_eq!(components.len(), 1, "ranking lives outside article#index");
        let HomeComponentValue::Shelf(mut ranked) = components.remove(0).value else {
            panic!("ranking parser should produce a shelf");
        };
        let featured_items = take_featured(&mut ranked)
            .into_iter()
            .filter_map(|item| match item.entry {
                MediaEntry::Novel(novel) => Some(featured_item(novel, item.rating, Vec::new())),
                _ => None,
            })
            .collect();
        components.insert(
            0,
            HomeComponent {
                title: Some("Most Read".into()),
                subtitle: None,
                value: HomeComponentValue::Featured(Featured::new(featured_items)),
            },
        );
        let HomeComponentValue::Featured(featured) = &components[0].value else {
            panic!("Most Read entries should produce a Featured component");
        };
        assert_eq!(featured.items.len(), 2);
        assert_eq!(featured.items[0].entry.key(), "shadow-slave");
        assert_eq!(featured.items[1].entry.key(), "reverend-insanity");
        ito_rs::catalog::validate_home(&HomeLayout { components }).unwrap();
    }

    const CACHED_RANKING: &str = include_str!("fixtures/home-ranking.html");

    #[test]
    fn cached_home_ranking_builds_one_shelf_per_rank_block() {
        let mut components = Vec::new();
        append_ranking_shelves(CACHED_RANKING, &mut components);
        let titles: Vec<_> = components
            .iter()
            .filter_map(|component| component.title.as_deref())
            .collect();
        assert_eq!(titles, ["Most Read", "New Trend", "User Rated"]);
        let HomeComponentValue::Shelf(most_read) = &components[0].value else {
            panic!("Most Read should be a shelf");
        };
        assert!(most_read.items.iter().all(|item| item.rating.is_none()));
        let HomeComponentValue::Shelf(user_rated) = &components[2].value else {
            panic!("User Rated should be a shelf");
        };
        let first = &user_rated.items[0];
        assert_eq!(first.entry.key(), "mysteries-of-immortal-puppet-master");
        assert_eq!(first.rating, Some(9.8));
    }

    const LIVE_HOME_RANKING: &str = include_str!("fixtures/home-live-ranking.html");

    #[test]
    fn live_home_ranking_builds_ranked_shelves_from_home_layout() {
        let mut components = Vec::new();
        append_ranking_shelves(LIVE_HOME_RANKING, &mut components);
        let titles: Vec<_> = components
            .iter()
            .filter_map(|component| component.title.as_deref())
            .collect();
        assert_eq!(titles, ["Most Read", "New Trend", "User Rated"]);
        let HomeComponentValue::Shelf(most_read) = &components[0].value else {
            panic!("Most Read should be a shelf");
        };
        let most_read_keys: Vec<_> = most_read.items.iter().map(|item| item.entry.key()).collect();
        assert_eq!(most_read_keys, ["shadow-slave", "reverend-insanity"]);
        let HomeComponentValue::Shelf(user_rated) = &components[2].value else {
            panic!("User Rated should be a shelf");
        };
        assert_eq!(user_rated.items[0].entry.key(), "mysteries-of-immortal-puppet-master");
        assert_eq!(user_rated.items[0].rating, Some(9.8));
        assert_eq!(user_rated.items[1].rating, Some(9.6));
    }
}
