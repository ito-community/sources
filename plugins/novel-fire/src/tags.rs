use super::*;
use ito_rs::controls::{ChoiceOption, OptionPage, OptionQuery, OptionRequest};
use std::collections::HashSet;

#[derive(Deserialize)]
struct Tags {
    data: Vec<Tag>,
}
#[derive(Deserialize)]
struct Tag {
    id: u64,
    name: String,
}
// The lookup has no ID-to-label route. Carry the observed label alongside the
// stable ID so saved selections can resolve without re-searching unrelated tags.
fn choice(id: u64, name: &str) -> Option<ChoiceOption> {
    let name = name.trim();
    let value = format!("{id}:{name}");
    (!name.is_empty() && value.len() <= 256 && !name.chars().any(char::is_control))
        .then(|| ChoiceOption::new(value, name))
}
pub fn id(value: &str) -> Option<&str> {
    let (id, name) = value.split_once(':')?;
    (!name.is_empty() && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}
fn parse(body: &[u8]) -> Result<Vec<ChoiceOption>> {
    let tags: Tags = serde_json::from_slice(body)
        .map_err(|_| Error::Host("Novel Fire returned an invalid tag catalogue".into()))?;
    let mut seen = HashSet::new();
    Ok(tags
        .data
        .into_iter()
        .filter(|t| seen.insert(t.id))
        .filter_map(|t| choice(t.id, &t.name))
        .collect())
}
fn selected(values: &[String]) -> Vec<ChoiceOption> {
    values
        .iter()
        .filter_map(|v| {
            let id = id(v)?.parse().ok()?;
            choice(id, v.split_once(':')?.1)
        })
        .collect()
}
pub fn options(request: OptionRequest) -> Result<OptionPage> {
    if request.catalog != "tags" {
        return Err(Error::Unsupported);
    }
    let (options, next_offset, total) = match &request.query {
        OptionQuery::Values(values) => (selected(values), None, None),
        OptionQuery::Search { text, offset } => {
            if text.chars().count() < 4 {
                return Ok(OptionPage {
                    options: vec![],
                    next_offset: None,
                    total: None,
                    revision: None,
                });
            }
            let all = parse(&success_body(
                Request::get(format!(
                    "{BASE_URL}/ajax/getTags?term={}",
                    browse::encode(text)
                ))
                .send()?,
            )?)?;
            // getTags ignores its page parameter; page its bounded result locally.
            let total = all.len() as u32;
            let end = offset.saturating_add(request.limit).min(total);
            let options = all
                .into_iter()
                .skip(*offset as usize)
                .take(request.limit as usize)
                .collect();
            (options, (end < total).then_some(end), Some(total))
        }
    };
    Ok(OptionPage {
        options,
        next_offset,
        total,
        revision: None,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_ids_and_labels_survive_selected_value_resolution() {
        let out=parse(br#"{"status":200,"data":[{"id":1729,"name":"Hero"},{"id":1295,"name":"Hero party"},{"id":1729,"name":"Hero"}]}"#).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(id(&out[0].value), Some("1729"));
        let request = OptionRequest {
            catalog: "tags".into(),
            query: OptionQuery::Values(vec![out[0].value.clone()]),
            limit: 1,
        };
        let page = OptionPage {
            options: selected(&[out[0].value.clone()]),
            next_offset: None,
            total: None,
            revision: None,
        };
        assert_eq!(page.options[0].label, "Hero");
        ito_rs::controls::validate_page(&page, &request).unwrap();
    }
}
