//! Validation of `settings.known_clients`.

use std::collections::HashMap;

use super::Validator;
use crate::model::{
    Config, MAX_CLIENT_DESCRIPTION, MAX_CLIENT_MATCHES, MAX_CLIENT_NAME, MAX_KNOWN_CLIENTS,
};

impl Validator {
    pub(super) fn known_clients(&mut self, c: &Config) {
        let clients = &c.settings.known_clients;
        if clients.len() > MAX_KNOWN_CLIENTS {
            self.error(
                "settings.known_clients",
                format!(
                    "at most {MAX_KNOWN_CLIENTS} known clients are allowed (got {})",
                    clients.len()
                ),
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, client) in clients.iter().enumerate() {
            let base = format!("settings.known_clients[{i}]");
            let name = client.name.trim();
            if name.is_empty()
                || name.chars().count() > MAX_CLIENT_NAME
                || name.chars().any(char::is_control)
            {
                self.error(
                    &format!("{base}.name"),
                    format!("must be 1 to {MAX_CLIENT_NAME} characters of single-line text"),
                );
            } else if client.name != name {
                self.error(
                    &format!("{base}.name"),
                    "must not start or end with a space",
                );
            } else if let Some(first) = seen.insert(&client.name, i) {
                self.error(
                    &format!("{base}.name"),
                    format!(
                        "name {:?} also appears in settings.known_clients[{first}]",
                        client.name
                    ),
                );
            }
            if client.r#match.is_empty() {
                self.error(
                    &format!("{base}.match"),
                    "list at least one IP address or network",
                );
            } else if client.r#match.len() > MAX_CLIENT_MATCHES {
                self.error(
                    &format!("{base}.match"),
                    format!(
                        "at most {MAX_CLIENT_MATCHES} addresses or networks per client (got {})",
                        client.r#match.len()
                    ),
                );
            }
            if let Some(text) = &client.description
                && (text.chars().count() > MAX_CLIENT_DESCRIPTION
                    || text.chars().any(|ch| ch.is_control() && ch != '\n'))
            {
                self.error(
                    &format!("{base}.description"),
                    format!("must be text of at most {MAX_CLIENT_DESCRIPTION} characters"),
                );
            }
        }
    }
}
