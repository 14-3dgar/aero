//! Modal dialogs a page opens (`alert`, `confirm`, `prompt`). The
//! renderer asks the browser through its resource loader with an encoded
//! [`Dialog`] in place of a URL (like storage.rs) and waits; the browser
//! shows the dialog and answers with a JSON [`Answer`] once the user
//! closes it.
use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Prefix of an encoded [`Dialog`] in place of a URL.
const PREFIX: &str = "aero-dialog:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Alert,
    Confirm,
    Prompt,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dialog {
    pub kind: Kind,
    pub message: String,
    /// A prompt's default value.
    pub default: String,
    /// The URL of the document that opened it.
    pub url: String,
}

/// How the user closed a dialog: OK (with a prompt's value) or Cancel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub accepted: bool,
    pub value: String,
}

impl Dialog {
    /// The dialog as a string a resource loader carries in place of a URL.
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("dialogs serialize");
        format!(
            "{PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }
    /// The dialog `text` encodes, or None when it is something else.
    pub fn decode(text: &str) -> Option<Self> {
        let encoded = text.strip_prefix(PREFIX)?;
        let json = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(encoded)
            .ok()?;
        serde_json::from_slice(&json).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialogs_round_trip_through_their_encoding() {
        let dialog = Dialog {
            kind: Kind::Prompt,
            message: "Name?\nfull".into(),
            default: "x".into(),
            url: "https://example.test/".into(),
        };
        assert_eq!(Dialog::decode(&dialog.encode()), Some(dialog));
        assert_eq!(Dialog::decode("https://example.test/"), None);
    }
}
