//! Audio preference changes presentation order, never the set of available streams.
use ito_rs::{
    Result,
    controls::{ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SettingsForm},
    models::anime::Video,
};

pub fn form() -> SettingsForm {
    SettingsForm::new(vec![ControlSection::new("playback", "Playback").control(
        Control::select("preferred_audio", "Preferred audio", OptionSource::inline(vec![ChoiceOption::new("sub", "Subtitled"), ChoiceOption::new("dub", "English dub")]), Some("sub".into()))
            .summary("Show the preferred audio first when both sub and dub are available. Other available streams remain selectable.")
    )])
}
pub fn arrange(videos: &mut [Video]) -> Result<()> {
    let values = ControlValues::settings(&form());
    order(videos, values.select("preferred_audio")? == Some("dub"));
    Ok(())
}
fn order(videos: &mut [Video], dub_first: bool) {
    if dub_first {
        videos.sort_by_key(|video| !video.quality.contains(" DUB "));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preference_reorders_without_hiding_fallback_streams() {
        let video = |label: &str| Video {
            quality: label.into(),
            url: "https://example.test/video.m3u8".into(),
            headers: None,
            audio_tracks: None,
            subtitles: None,
        };
        let mut videos = vec![video("Auto SUB Ryu"), video("Auto DUB Ryu")];
        order(&mut videos, true);
        assert_eq!(videos.len(), 2);
        assert_eq!(videos[0].quality, "Auto DUB Ryu");
        assert_eq!(videos[1].quality, "Auto SUB Ryu");
        let values = ControlValues::settings_with(&form(), |_| None);
        assert_eq!(
            values.select("preferred_audio").expect("audio"),
            Some("sub")
        );
    }
}
