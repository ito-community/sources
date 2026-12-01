//! Paid and early-access chapter visibility.
use ito_rs::Result;
use ito_rs::controls::{Control, ControlSection, ControlValues, SettingsForm};

pub fn form() -> SettingsForm {
    SettingsForm::new(vec![ControlSection::new("chapters", "Chapters").control(
        Control::toggle("show_locked", "Show locked chapters", true).summary(
            "Include paid and early-access chapters in lists and home updates. Unlock them on Vortex Scans to read.",
        ),
    )])
}

pub fn show_locked() -> Result<bool> {
    ControlValues::settings(&form()).toggle("show_locked")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn show_locked_defaults_on_without_a_saved_value() {
        let values = ControlValues::settings_with(&form(), |_| None);
        assert!(values.toggle("show_locked").expect("toggle value"));
    }
}
