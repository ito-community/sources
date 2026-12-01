use ito_rs::net::Request;

pub const BASE_URL: &str = "https://asurascans.com";
pub const API_URL: &str = "https://api.asurascans.com/api";

/// A JSON request to the same API the site's browse and search components use.
pub fn api_request(path: &str) -> Request {
	let mut request = Request::get(format!("{API_URL}{path}"));
	request.header("Accept", "application/json");
	request
}

/// Reads a successful API response, without leaking its body into an error.
pub fn api_get(path: &str) -> ito_rs::Result<Vec<u8>> {
	let response = api_request(path).send()?;
	check_response(response.status, &response.body)?;
	Ok(response.body)
}

/// Returns the ID of a manga from a URL.
pub fn get_manga_key(url: &str) -> Option<String> {
	let path = url.split(['?', '#']).next()?;
	let segment = path.split('/').skip_while(|segment| *segment != "comics").nth(1)?;
	if segment.is_empty() { return None; }
	// Both the canonical URL with an eight-hex suffix and the redirecting bare slug are live.
	// Only remove the actual suffix, never the last word of a bare hyphenated series slug.
	let key = match segment.rsplit_once('-') {
		Some((slug, suffix)) if suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()) => slug,
		_ => segment,
	};
	(!key.is_empty()).then(|| key.to_owned())
}


/// Returns full URL of a manga from a manga ID.
pub fn get_manga_url(manga_id: &str) -> String {
	format!("{BASE_URL}/comics/{manga_id}")
}

/// Returns full URL of a chapter from a chapter ID and manga ID.
pub fn get_chapter_url(chapter_id: &str, manga_id: &str) -> String {
	format!("{BASE_URL}/comics/{manga_id}/chapter/{chapter_id}")
}

/// The headers every HTML page request carries. Asura Scans challenges `/comics/*` pages that ask
/// for `*/*`, so pages ask for HTML the way a browser does. The User-Agent is left to the host.
fn page_headers() -> [(&'static str, &'static str); 1] {
	[(
		"Accept",
		"text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
	)]
}

/// Builds a GET request for an HTML page of the site.
pub fn page_request(url: &str) -> Request {
	let mut request = Request::get(url);
	for (name, value) in page_headers() {
		request.header(name, value);
	}
	request
}

/// Recognises a Cloudflare verification page from its markers only; the body is never returned.
fn is_challenge_page(body: &[u8]) -> bool {
	let text = String::from_utf8_lossy(body);
	text.contains("cf-chl-")
		|| text.contains("<title>Just a moment")
		|| text.contains("<title>Attention Required!")
}

/// Maps a page that did not load to its error. A verification page means the site is asking the
/// user, so the host opens the site for it.
pub fn check_response(status: i32, body: &[u8]) -> ito_rs::Result<()> {
	if is_challenge_page(body) {
		return Err(ito_rs::Error::NeedsLogin(
			"Open Asura Scans in the source browser to complete site verification".into(),
		));
	}
	match status {
		200..=299 => Ok(()),
		401 => Err(ito_rs::Error::NeedsLogin(
			"Sign in to Asura Scans in the source browser".into(),
		)),
		403 => Err(ito_rs::Error::Server("Asura Scans denied the request".into())),
		404 => Err(ito_rs::Error::NotFound(
			"Asura Scans could not find that page".into(),
		)),
		status => Err(ito_rs::Error::Server(format!(
			"Asura Scans returned HTTP {status}"
		))),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn both_observed_url_forms_preserve_the_series_identity() {
		assert_eq!(get_manga_key("https://asurascans.com/comics/overgeared"), Some("overgeared".into()));
		assert_eq!(get_manga_key("https://asurascans.com/comics/damn-reincarnation"), Some("damn-reincarnation".into()));
		assert_eq!(get_manga_key("https://asurascans.com/comics/damn-reincarnation-ce13e3a9/chapter/102?q=1#reader"), Some("damn-reincarnation".into()));
		assert_eq!(get_manga_key("https://asurascans.com/comics/"), None);
	}

	#[test]
	fn verification_pages_are_reported_as_needing_the_site() {
		let challenge = b"<html><head><title>Just a moment...</title></head></html>";
		assert!(matches!(
			check_response(403, challenge),
			Err(ito_rs::Error::NeedsLogin(_))
		));
		assert!(matches!(
			check_response(200, challenge),
			Err(ito_rs::Error::NeedsLogin(_))
		));
		assert!(matches!(
			check_response(503, b"<script src='/cf-chl-x.js'></script>"),
			Err(ito_rs::Error::NeedsLogin(_))
		));
	}

	#[test]
	fn refusals_and_missing_pages_keep_their_categories() {
		assert!(check_response(200, b"<h1>Series</h1>").is_ok());
		assert!(matches!(
			check_response(403, b"<html>denied</html>"),
			Err(ito_rs::Error::Server(_))
		));
		assert!(matches!(
			check_response(404, b""),
			Err(ito_rs::Error::NotFound(_))
		));
		assert!(matches!(
			check_response(500, b""),
			Err(ito_rs::Error::Server(_))
		));
	}

	#[test]
	fn page_requests_ask_for_html_and_leave_the_user_agent_to_the_host() {
		let headers = page_headers();
		assert!(headers
			.iter()
			.any(|(name, value)| *name == "Accept" && value.starts_with("text/html")));
		assert!(headers
			.iter()
			.all(|(name, _)| !name.eq_ignore_ascii_case("user-agent")));
	}
}
