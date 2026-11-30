//! Source settings. The only setting is whether locked chapters are listed.

use ito_rs::Result;
use ito_rs::controls::{Control, ControlSection, ControlValues, SettingsForm};

/// Setting id for listing locked chapters.
pub const SHOW_LOCKED: &str = "show_locked";

/// The settings form shown by the host.
pub fn form() -> SettingsForm {
    SettingsForm::new(vec![ControlSection::new("chapters", "Chapters").control(
        Control::toggle(
            SHOW_LOCKED,
            "Show locked chapters",
            false,
        )
        .summary(
            "Lists locked chapters too, in chapter lists and in Recently Updated on the home page. Reading them needs an account that has unlocked them on the site.",
        ),
    )])
}

/// Whether locked chapters should be listed, from the stored setting (off by default).
pub fn show_locked() -> Result<bool> {
    ControlValues::settings(&form()).toggle(SHOW_LOCKED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locked_chapters_are_hidden_by_default() {
        // An empty store: the form's own default decides, without reading the host's settings.
        let values = ControlValues::settings_with(&form(), |_| None);
        assert!(!values.toggle(SHOW_LOCKED).expect("default setting"));
    }
}
