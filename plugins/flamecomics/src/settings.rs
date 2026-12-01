//! Source settings. The only setting is whether early-access chapters are listed.

use ito_rs::Result;
use ito_rs::controls::{Control, ControlSection, ControlValues, SettingsForm};

/// Setting id for listing locked chapters.
pub const SHOW_LOCKED: &str = "show_locked";

/// The settings form shown by the host.
pub fn form() -> SettingsForm {
    SettingsForm::new(vec![
        ControlSection::new("chapters", "Chapters").control(
            Control::toggle(SHOW_LOCKED, "Show locked chapters", true).summary(
                "Also lists early-access novel chapters with a lock, including in Latest Novels on the home page.",
            ),
        ),
    ])
}

/// Whether locked chapters should be listed, from the stored setting (on by default).
pub fn show_locked() -> Result<bool> {
    ControlValues::settings(&form()).toggle(SHOW_LOCKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ito_rs::controls::validate_form;

    #[test]
    fn locked_chapters_are_shown_by_default() {
        // An empty store: the form's own default decides, without reading the host's settings.
        let values = ControlValues::settings_with(&form(), |_| None);
        assert!(values.toggle(SHOW_LOCKED).expect("default setting"));
    }

    #[test]
    fn stored_off_value_hides_locked_chapters() {
        let values = ControlValues::settings_with(&form(), |id| {
            (id == SHOW_LOCKED).then(|| "false".to_owned())
        });
        assert!(!values.toggle(SHOW_LOCKED).expect("stored setting"));
    }

    #[test]
    fn form_passes_sdk_validation() {
        validate_form(&form()).expect("SDK accepts the settings form");
    }
}
