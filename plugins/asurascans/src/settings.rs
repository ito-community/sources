//! The site's paid and early-access chapters can be shown or hidden.
use ito_rs::Result;
use ito_rs::controls::{Control, ControlSection, ControlValues, SettingsForm};

pub fn form() -> SettingsForm {
    SettingsForm::new(vec![ControlSection::new("chapters", "Chapters").control(
        Control::toggle("show_locked", "Show locked chapters", true).summary(
            "Include paid and early-access chapters in chapter lists and home updates. Reading them requires unlocking them on Asura Scans.",
        ),
    )])
}

pub fn show_locked() -> Result<bool> {
    ControlValues::settings(&form()).toggle("show_locked")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::controls::validate_form;

    #[test]
    fn default_is_on_and_existing_saved_choices_are_preserved() {
        validate_form(&form()).expect("valid settings form");
        assert!(
            ControlValues::settings_with(&form(), |_| None)
                .toggle("show_locked")
                .expect("default")
        );
        assert!(
            !ControlValues::settings_with(&form(), |_| Some("false".into()))
                .toggle("show_locked")
                .expect("saved choice")
        );
    }
}
