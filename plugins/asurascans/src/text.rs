//! Text helpers: the site sends descriptions as small HTML fragments, and its pages carry data in
//! HTML attributes, so both need entity decoding.

/// Decodes the character references the site uses: the five named XML ones, `&nbsp;`, and numeric
/// references. A reference that is not recognised is kept as written. Decoding is a single pass,
/// so `&amp;quot;` becomes `&quot;`, not `"`.
pub fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        match tail.find(';').and_then(|end| {
            // A reference is short; a distant ';' belongs to the surrounding text.
            (end <= 10).then(|| (decode_reference(&tail[1..end]), end))
        }) {
            Some((Some(decoded), end)) => {
                out.push(decoded);
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn decode_reference(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => {
            let digits = name.strip_prefix('#')?;
            let code = match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

/// Plain text from the HTML fragment of a description. Paragraph and line breaks become line
/// breaks, other tags are dropped, character references are decoded, and blank runs collapse. A
/// `<` that does not start a tag (as in `<Title>` written without escaping) stays text.
pub fn html_to_text(html: &str) -> String {
    let mut raw = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        let (text, tail) = rest.split_at(open);
        raw.push_str(&decode_entities(text));
        let starts_tag = tail[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '/' || c == '!');
        match tail.find('>').filter(|_| starts_tag) {
            Some(close) => {
                raw.push_str(tag_break(&tail[1..close]));
                rest = &tail[close + 1..];
            }
            None => {
                raw.push('<');
                rest = &tail[1..];
            }
        }
    }
    raw.push_str(&decode_entities(rest));
    tidy(&raw)
}

/// The text a tag stands for: a line break for `<br>`, a paragraph break for block boundaries.
fn tag_break(tag: &str) -> &'static str {
    let name: String = tag
        .trim_start_matches('/')
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match name.as_str() {
        "br" => "\n",
        "p" | "div" | "li" | "ul" | "ol" | "blockquote" | "h1" | "h2" | "h3" | "h4" => "\n\n",
        _ => "",
    }
}

/// Trims each line, collapses runs of blanks inside a line, and allows at most one empty line
/// between paragraphs.
fn tidy(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.split('\n') {
        let line = line
            .split(|c: char| c.is_whitespace())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if line.is_empty() && lines.last().is_none_or(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// `text` limited to `max` UTF-8 bytes. A longer text is cut at a word boundary and ends with `…`.
pub fn clamp_bytes(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    const ELLIPSIS: &str = "…";
    let budget = max.saturating_sub(ELLIPSIS.len());
    let mut end = budget;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = &text[..end];
    let cut = match cut.rfind(char::is_whitespace) {
        Some(space) if space > 0 => &cut[..space],
        _ => cut,
    };
    format!("{}{ELLIPSIS}", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_decode_once_and_unknown_references_survive() {
        assert_eq!(
            decode_entities("a &amp; b &lt;c&gt; &quot;d&quot;"),
            "a & b <c> \"d\""
        );
        assert_eq!(decode_entities("&amp;quot;"), "&quot;");
        assert_eq!(decode_entities("&#8217; &#x2019; &#39;"), "’ ’ '");
        assert_eq!(
            decode_entities("fish & chips; AT&T &bogus; &"),
            "fish & chips; AT&T &bogus; &"
        );
        assert_eq!(
            decode_entities("&#xD800; &#99999999999;"),
            "&#xD800; &#99999999999;"
        );
    }

    /// The description of "Surviving as a Fourth-Class Extra in a Ruined World", as the home page
    /// carries it: escaped angle brackets around a title, bold and italic runs, `<br><br>` gaps.
    #[test]
    fn real_descriptions_keep_their_text_and_paragraphs() {
        let html = "<p>[By the <strong>Studio</strong> that brought you &lt;<strong><em>Regressor of the Fallen family</em></strong>&gt; and <strong><em>Many more!</em></strong>]<br><br>Six years ago, Morita Eisuke quit his job.</p><p>Then, without warning, the world came to an end\u{2014}and the \u{201c}System Reset\u{201d} was forcibly activated.</p>";
        assert_eq!(
            html_to_text(html),
            "[By the Studio that brought you <Regressor of the Fallen family> and Many more!]\n\nSix years ago, Morita Eisuke quit his job.\n\nThen, without warning, the world came to an end\u{2014}and the \u{201c}System Reset\u{201d} was forcibly activated."
        );
    }

    #[test]
    fn plain_text_and_stray_angle_brackets_pass_through() {
        assert_eq!(
            html_to_text("Shin Youngwoo (a.k.a. Greed), 3 < 5 and <3"),
            "Shin Youngwoo (a.k.a. Greed), 3 < 5 and <3"
        );
        assert_eq!(html_to_text("  <p> </p>  "), "");
        assert_eq!(html_to_text("one<br/>two<br />three"), "one\ntwo\nthree");
        assert_eq!(html_to_text("a&nbsp;&nbsp;b"), "a b");
    }

    #[test]
    fn clamping_cuts_at_a_word_without_splitting_characters() {
        assert_eq!(clamp_bytes("short", 20), "short");
        assert_eq!(clamp_bytes("alpha beta gamma delta", 14), "alpha beta…");
        let clamped = clamp_bytes("日本語のタイトルですよ", 10);
        assert!(clamped.len() <= 10, "{clamped}");
        assert!(clamped.ends_with('…'));
        let long = "word ".repeat(1_000);
        assert!(clamp_bytes(&long, 2_048).len() <= 2_048);
    }
}
