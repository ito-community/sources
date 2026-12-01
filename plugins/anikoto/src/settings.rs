use ito_rs::Result;
use ito_rs::controls::{
    ChoiceOption, Control, ControlSection, ControlValues, OptionSource, SettingsForm,
};

pub fn form() -> SettingsForm {
    SettingsForm::new(vec![
        ControlSection::new("playback", "Playback").control(
            Control::select(
                "audio",
                "Preferred audio",
                OptionSource::inline(vec![
                    ChoiceOption::new("sub", "Subtitled"),
                    ChoiceOption::new("dub", "Dubbed"),
                ]),
                Some("sub".into()),
            )
            .summary("Lists the preferred audio first. Other available audio remains playable."),
        ),
    ])
}

pub fn preferred_audio() -> Result<String> {
    Ok(ControlValues::settings(&form())
        .select("audio")?
        .unwrap_or("sub")
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audio_defaults_and_saved_choice_validate() {
        ito_rs::controls::validate_form(&form()).unwrap();
        assert_eq!(
            ControlValues::settings_with(&form(), |_| None)
                .select("audio")
                .unwrap(),
            Some("sub")
        );
        assert_eq!(
            ControlValues::settings_with(&form(), |_| Some("dub".into()))
                .select("audio")
                .unwrap(),
            Some("dub")
        );
    }
}
