//! Chapter list policy: hidden scanlators and optional collapsing of alternative versions.
//!
//! Collapsing only hides other groups' copies of a chapter number. Chapters without a number
//! and a group's own chapters sharing a number are always kept, so nothing is lost when a
//! site numbers extras or splits a chapter. Chapter ids are never rewritten.

use std::cmp::{Ordering, Reverse};
use std::collections::HashMap;

use ito_rs::models::{CatalogCompleteness, CatalogScope, ChapterCatalog};

use crate::models::{ChapterItem, LockedChapter, Scanlator};
use crate::settings::{Alternatives, ChapterPreferences};

/// Applies the chapter preferences and orders the list by descending chapter number.
pub fn select(
    mut chapters: Vec<ChapterItem>,
    groups: &[Scanlator],
    preferences: &ChapterPreferences,
) -> Vec<ChapterItem> {
    let groups = Groups { groups };
    if !preferences.hidden_scanlators.is_empty() {
        chapters.retain(|chapter| {
            groups
                .position(chapter, &preferences.hidden_scanlators)
                .is_none()
        });
    }
    if preferences.alternatives != Alternatives::ShowAll {
        chapters = collapse(chapters, &groups, preferences);
    }
    // Stable, so the site's order is kept among equal numbers.
    chapters.sort_by(|a, b| match (a.number, b.number) {
        (Some(a), Some(b)) => (b + 0.0).total_cmp(&(a + 0.0)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    chapters
}

/// Describes the list [`select`] returns for these preferences. The scope is `AllEligible` only
/// when no alternative is collapsed and no group is hidden, and `Visible` otherwise. Completeness
/// stays `Partial` until the chapter endpoint's coverage is confirmed: the endpoint is
/// undocumented, and the series page's chapter count does not always match the list it returns.
pub fn catalog(preferences: &ChapterPreferences) -> ChapterCatalog {
    let every_upload = preferences.alternatives == Alternatives::ShowAll
        && preferences.hidden_scanlators.is_empty()
        && preferences.show_locked;
    ChapterCatalog {
        scope: if every_upload {
            CatalogScope::AllEligible
        } else {
            CatalogScope::Visible
        },
        completeness: CatalogCompleteness::Partial,
    }
}

/// The locked chapters to list beside the readable `chapters`, which are already selected.
/// Chapters the settings hide are dropped, and so are those without a number, which the series
/// page gives no other identity. When alternative versions are collapsed, a locked copy of a
/// number that is readable is an alternative too and is dropped. A group lists a number once.
pub fn select_locked(
    locked: Vec<LockedChapter>,
    readable: &[ChapterItem],
    groups: &[Scanlator],
    preferences: &ChapterPreferences,
) -> Vec<LockedChapter> {
    if !preferences.show_locked {
        return Vec::new();
    }
    let groups = Groups { groups };
    let readable_numbers: Vec<u64> = readable
        .iter()
        .filter_map(|chapter| chapter.number.map(number_key))
        .collect();
    let mut seen = std::collections::HashSet::new();
    locked
        .into_iter()
        .filter(|chapter| {
            let Some(number) = chapter.number.filter(|number| number.is_finite()) else {
                return false;
            };
            let id = chapter.scanlation_manga_id.as_deref();
            groups
                .position_of(id, &preferences.hidden_scanlators)
                .is_none()
                && (preferences.alternatives == Alternatives::ShowAll
                    || !readable_numbers.contains(&number_key(number)))
                && seen.insert((
                    if preferences.alternatives == Alternatives::ShowAll {
                        id.map(str::to_owned)
                    } else {
                        None
                    },
                    number_key(number),
                ))
        })
        .collect()
}

/// The key of a locked chapter. The series page gives it no id, so it is named by its group and
/// number, which keeps it stable across refreshes. Readable chapter ids never start this way.
pub fn locked_key(chapter: &LockedChapter) -> Option<String> {
    let number = chapter.number.filter(|number| number.is_finite())?;
    Some(format!(
        "{LOCKED_PREFIX}{}:{}",
        chapter.scanlation_manga_id.as_deref().unwrap_or_default(),
        number + 0.0
    ))
}

/// Whether a chapter key names a locked chapter.
pub fn is_locked_key(key: &str) -> bool {
    key.starts_with(LOCKED_PREFIX)
}

const LOCKED_PREFIX: &str = "locked:";
struct Groups<'a> {
    groups: &'a [Scanlator],
}

impl Groups<'_> {
    fn get(&self, chapter: &ChapterItem) -> Option<&Scanlator> {
        let id = chapter.scanlation_manga_id.as_deref()?;
        self.groups.iter().find(|group| group.id == id)
    }

    /// Where the chapter's group appears in a list of group names or ids.
    fn position(&self, chapter: &ChapterItem, names: &[String]) -> Option<usize> {
        self.position_of(chapter.scanlation_manga_id.as_deref(), names)
    }

    /// Where the group with this series-scoped id appears in a list of group names or ids.
    fn position_of(&self, id: Option<&str>, names: &[String]) -> Option<usize> {
        let id = id?;
        let name = self
            .groups
            .iter()
            .find(|group| group.id == id)
            .map(|group| group.name.as_str());
        names.iter().position(|entry| {
            entry == id || name.is_some_and(|name| crate::settings::same_name(name, entry))
        })
    }
}

fn collapse(
    chapters: Vec<ChapterItem>,
    groups: &Groups,
    preferences: &ChapterPreferences,
) -> Vec<ChapterItem> {
    // The best version of each chapter number.
    let mut best: HashMap<u64, usize> = HashMap::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let Some(number) = chapter.number else {
            continue;
        };
        best.entry(number_key(number))
            .and_modify(|current| {
                if compare(chapter, &chapters[*current], groups, preferences).is_lt() {
                    *current = index;
                }
            })
            .or_insert(index);
    }
    let winners: HashMap<u64, Option<String>> = best
        .into_iter()
        .map(|(key, index)| (key, chapters[index].scanlation_manga_id.clone()))
        .collect();
    chapters
        .into_iter()
        .filter(|chapter| {
            chapter.number.is_none_or(|number| {
                winners.get(&number_key(number)) == Some(&chapter.scanlation_manga_id)
            })
        })
        .collect()
}

/// Orders versions of one chapter number, best first. Total, so the result doesn't depend
/// on the order the site lists chapters in.
fn compare(
    a: &ChapterItem,
    b: &ChapterItem,
    groups: &Groups,
    preferences: &ChapterPreferences,
) -> Ordering {
    let preferred = |chapter: &ChapterItem| {
        groups
            .position(chapter, &preferences.preferred_scanlators)
            .unwrap_or(usize::MAX)
    };
    let score = |chapter: &ChapterItem| {
        groups
            .get(chapter)
            .and_then(|group| group.score)
            .unwrap_or(f64::NEG_INFINITY)
    };
    let uploaded = |chapter: &ChapterItem| chapter.created_at.unwrap_or(i64::MIN);
    let pages = |chapter: &ChapterItem| chapter.page_count.unwrap_or(0);

    preferred(a)
        .cmp(&preferred(b))
        .then_with(|| match preferences.alternatives {
            Alternatives::HighestVoted => score(b).total_cmp(&score(a)),
            Alternatives::NewestUpload | Alternatives::ShowAll => Ordering::Equal,
            Alternatives::MostPages => pages(b).cmp(&pages(a)),
        })
        .then_with(|| Reverse(uploaded(a)).cmp(&Reverse(uploaded(b))))
        .then_with(|| a.id.cmp(&b.id))
}

/// Groups `0.0` with `-0.0`; other values compare by their exact bits.
fn number_key(number: f64) -> u64 {
    (number + 0.0).to_bits()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapter(
        id: &str,
        group: &str,
        number: Option<f64>,
        created_at: i64,
        pages: u32,
    ) -> ChapterItem {
        ChapterItem {
            id: id.into(),
            scanlation_manga_id: Some(group.into()),
            number,
            title: None,
            created_at: Some(created_at),
            page_count: Some(pages),
        }
    }

    fn group(id: &str, name: &str, score: f64) -> Scanlator {
        Scanlator {
            id: id.into(),
            name: name.into(),
            score: Some(score),
        }
    }

    fn preferences(alternatives: Alternatives) -> ChapterPreferences {
        ChapterPreferences {
            hidden_scanlators: Vec::new(),
            preferred_scanlators: Vec::new(),
            alternatives,
            show_locked: true,
        }
    }

    fn ids(chapters: &[ChapterItem]) -> Vec<&str> {
        chapters.iter().map(|chapter| chapter.id.as_str()).collect()
    }

    fn sample() -> Vec<ChapterItem> {
        vec![
            chapter("a1", "a", Some(1.0), 10, 20),
            chapter("b1", "b", Some(1.0), 30, 25),
            chapter("a2", "a", Some(2.0), 40, 18),
            chapter("a2-extra", "a", Some(2.0), 41, 5),
            chapter("b2", "b", Some(2.0), 35, 30),
            chapter("b1.5", "b", Some(1.5), 32, 12),
            chapter("special", "b", None, 50, 3),
            chapter("a0", "a", Some(-0.0), 1, 2),
            chapter("b0", "b", Some(0.0), 2, 2),
        ]
    }

    #[test]
    fn showing_all_versions_only_orders_by_number() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 2.0)];
        let result = select(sample(), &groups, &preferences(Alternatives::ShowAll));
        assert_eq!(
            ids(&result),
            [
                "a2", "a2-extra", "b2", "b1.5", "a1", "b1", "a0", "b0", "special"
            ]
        );
    }

    #[test]
    fn collapsing_keeps_the_winning_group_with_its_own_duplicates() {
        let groups = [group("a", "Alpha", 9.0), group("b", "Beta", 2.0)];
        let result = select(sample(), &groups, &preferences(Alternatives::HighestVoted));
        assert_eq!(
            ids(&result),
            ["a2", "a2-extra", "b1.5", "a1", "a0", "special"]
        );
    }

    #[test]
    fn collapsing_does_not_depend_on_site_order() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 1.0)];
        let mode = preferences(Alternatives::MostPages);
        let forward = select(sample(), &groups, &mode);
        let mut reversed_input = sample();
        reversed_input.reverse();
        let reversed = select(reversed_input, &groups, &mode);
        assert_eq!(ids(&forward), ["b2", "b1.5", "b1", "b0", "special"]);
        // Equal page counts for 0 fall back to the newest upload.
        assert_eq!(ids(&forward), ids(&reversed));
    }

    #[test]
    fn preferred_groups_win_before_the_selected_measure() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 9.0)];
        let mut mode = preferences(Alternatives::NewestUpload);
        mode.preferred_scanlators = vec!["alpha".into()];
        let result = select(sample(), &groups, &mode);
        assert_eq!(
            ids(&result),
            ["a2", "a2-extra", "b1.5", "a1", "a0", "special"]
        );
    }

    #[test]
    fn hidden_groups_match_by_name_or_id() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 9.0)];
        let mut mode = preferences(Alternatives::ShowAll);
        mode.hidden_scanlators = vec!["BETA".into()];
        assert_eq!(
            ids(&select(sample(), &groups, &mode)),
            ["a2", "a2-extra", "a1", "a0"]
        );
        mode.hidden_scanlators = vec!["a".into()];
        assert_eq!(
            ids(&select(sample(), &groups, &mode)),
            ["b2", "b1.5", "b1", "b0", "special"]
        );
    }

    #[test]
    fn hidden_group_remains_ineligible_when_alternatives_are_collapsed() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 9.0)];
        let mut mode = preferences(Alternatives::HighestVoted);
        mode.hidden_scanlators = vec!["b".into()];

        assert_eq!(
            ids(&select(sample(), &groups, &mode)),
            ["a2", "a2-extra", "a1", "a0"]
        );
    }

    #[test]
    fn hiding_by_series_group_id_ignores_the_display_name() {
        let chapter = chapter("stable", "group-id", Some(1.0), 1, 1);
        let renamed_group = [group("group-id", "Renamed", 1.0)];
        let mut mode = preferences(Alternatives::ShowAll);
        mode.hidden_scanlators = vec!["group-id".into()];

        assert!(select(vec![chapter], &renamed_group, &mode).is_empty());
    }

    #[test]
    fn hiding_by_an_old_display_name_stops_matching_after_a_rename() {
        let chapter = chapter("stable", "group-id", Some(1.0), 1, 1);
        let renamed_group = [group("group-id", "Renamed", 1.0)];
        let mut mode = preferences(Alternatives::ShowAll);
        mode.hidden_scanlators = vec!["Old Name".into()];

        assert_eq!(
            ids(&select(vec![chapter.clone()], &renamed_group, &mode)),
            ["stable"]
        );
        mode.hidden_scanlators = vec!["renamed".into()];
        assert!(select(vec![chapter], &renamed_group, &mode).is_empty());
    }

    #[test]
    fn same_number_groups_remain_distinct_and_same_group_splits_survive() {
        let groups = [group("a", "Alpha", 2.0), group("b", "Beta", 1.0)];
        let chapters = vec![
            chapter("a-part-one", "a", Some(1.0), 1, 10),
            chapter("a-part-two", "a", Some(1.0), 2, 10),
            chapter("b-version", "b", Some(1.0), 3, 10),
        ];

        let collapsed = select(
            chapters.clone(),
            &groups,
            &preferences(Alternatives::HighestVoted),
        );
        assert_eq!(ids(&collapsed), ["a-part-one", "a-part-two"]);

        let all = select(chapters, &groups, &preferences(Alternatives::ShowAll));
        assert_eq!(ids(&all), ["a-part-one", "a-part-two", "b-version"]);
    }

    #[test]
    fn close_but_distinct_numbers_are_not_collapsed_together() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 2.0)];
        let just_above_one = f64::from_bits(1.0f64.to_bits() + 1);
        let chapters = vec![
            chapter("one", "a", Some(1.0), 1, 10),
            chapter("next_float", "b", Some(just_above_one), 2, 10),
        ];

        assert_eq!(
            ids(&select(
                chapters,
                &groups,
                &preferences(Alternatives::HighestVoted)
            )),
            ["next_float", "one"]
        );
    }

    #[test]
    fn catalog_claims_every_upload_only_when_nothing_is_collapsed_or_hidden() {
        assert_eq!(
            catalog(&preferences(Alternatives::ShowAll)).scope,
            CatalogScope::AllEligible
        );
        assert_eq!(
            catalog(&preferences(Alternatives::HighestVoted)).scope,
            CatalogScope::Visible
        );
        let mut hidden = preferences(Alternatives::ShowAll);
        hidden.hidden_scanlators = vec!["beta".into()];
        assert_eq!(catalog(&hidden).scope, CatalogScope::Visible);
        assert_eq!(
            catalog(&preferences(Alternatives::ShowAll)).completeness,
            CatalogCompleteness::Partial
        );
        assert_eq!(catalog(&hidden).completeness, CatalogCompleteness::Partial);
    }

    fn locked(group: &str, number: Option<f64>) -> LockedChapter {
        LockedChapter {
            scanlation_manga_id: Some(group.into()),
            number,
            title: None,
            url: Some("https://source.example/chapter".into()),
        }
    }

    fn locked_numbers(chapters: &[LockedChapter]) -> Vec<f64> {
        chapters
            .iter()
            .filter_map(|chapter| chapter.number)
            .collect()
    }

    #[test]
    fn locked_chapters_follow_the_show_locked_setting() {
        let groups = [group("a", "Alpha", 1.0)];
        let list = vec![locked("a", Some(3.0)), locked("a", Some(2.0))];
        let mut mode = preferences(Alternatives::ShowAll);
        assert_eq!(
            locked_numbers(&select_locked(list.clone(), &[], &groups, &mode)),
            [3.0, 2.0]
        );
        mode.show_locked = false;
        assert!(select_locked(list, &[], &groups, &mode).is_empty());
    }

    #[test]
    fn locked_chapters_need_a_number_and_are_listed_once_per_group() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 1.0)];
        let list = vec![
            locked("a", Some(5.0)),
            locked("a", Some(5.0)),
            locked("b", Some(5.0)),
            locked("a", None),
            locked("a", Some(f64::NAN)),
        ];
        let kept = select_locked(list, &[], &groups, &preferences(Alternatives::ShowAll));
        assert_eq!(locked_numbers(&kept), [5.0, 5.0]);
        let keys: Vec<String> = kept.iter().filter_map(locked_key).collect();
        assert_eq!(keys, ["locked:a:5", "locked:b:5"]);
    }

    #[test]
    fn locked_chapters_respect_hidden_groups() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 1.0)];
        let list = vec![locked("a", Some(5.0)), locked("b", Some(6.0))];
        let mut mode = preferences(Alternatives::ShowAll);
        mode.hidden_scanlators = vec!["beta".into()];
        assert_eq!(
            locked_numbers(&select_locked(list, &[], &groups, &mode)),
            [5.0]
        );
    }

    #[test]
    fn collapsing_drops_locked_alternatives_including_readable_copies() {
        let groups = [group("a", "Alpha", 1.0), group("b", "Beta", 1.0)];
        let readable = vec![chapter("a2", "a", Some(2.0), 1, 1)];
        let list = vec![
            locked("b", Some(2.0)),
            locked("b", Some(3.0)),
            locked("a", Some(3.0)),
        ];
        let collapsed = select_locked(
            list.clone(),
            &readable,
            &groups,
            &preferences(Alternatives::HighestVoted),
        );
        assert_eq!(locked_numbers(&collapsed), [3.0]);
        let all = select_locked(
            list,
            &readable,
            &groups,
            &preferences(Alternatives::ShowAll),
        );
        assert_eq!(locked_numbers(&all), [2.0, 3.0, 3.0]);
    }

    #[test]
    fn hiding_locked_chapters_narrows_the_catalog() {
        let mut mode = preferences(Alternatives::ShowAll);
        mode.show_locked = false;
        assert_eq!(catalog(&mode).scope, CatalogScope::Visible);
    }
}
