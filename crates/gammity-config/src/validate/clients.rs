//! Validation of `settings.known_clients`.

use std::collections::HashMap;

use super::Validator;
use crate::model::{
    Config, MAX_CLIENT_DESCRIPTION, MAX_CLIENT_MATCHES, MAX_CLIENT_NAME, MAX_CLIENT_PATTERN,
    MAX_CLIENT_PATTERNS, MAX_KNOWN_CLIENTS, MAX_KNOWN_PLAYERS, MAX_PLAYER_PATTERN,
    MAX_PLAYER_PATTERNS,
};

impl Validator {
    /// Checks a list of user agent texts: at most `max_count` entries, each 1 to `max_len`
    /// characters of single-line text.
    fn agent_patterns(&mut self, path: &str, list: &[String], max_count: usize, max_len: usize) {
        if list.len() > max_count {
            self.error(
                path,
                format!("at most {max_count} user agent texts (got {})", list.len()),
            );
        }
        for (j, p) in list.iter().enumerate() {
            if p.trim().is_empty() || p.chars().count() > max_len || p.chars().any(char::is_control)
            {
                self.error(
                    &format!("{path}[{j}]"),
                    format!("must be 1 to {max_len} characters of single-line text"),
                );
            }
        }
    }

    pub(super) fn known_players(&mut self, c: &Config) {
        let players = &c.settings.known_players;
        if players.len() > MAX_KNOWN_PLAYERS {
            self.error(
                "settings.known_players",
                format!(
                    "at most {MAX_KNOWN_PLAYERS} known players are allowed (got {})",
                    players.len()
                ),
            );
        }
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, player) in players.iter().enumerate() {
            let base = format!("settings.known_players[{i}]");
            let name = player.name.trim();
            if name.is_empty()
                || name.chars().count() > MAX_CLIENT_NAME
                || name.chars().any(char::is_control)
                || player.name != name
            {
                self.error(
                    &format!("{base}.name"),
                    format!(
                        "must be 1 to {MAX_CLIENT_NAME} characters of single-line text, without spaces around it"
                    ),
                );
            } else if let Some(first) = seen.insert(&player.name, i) {
                self.error(
                    &format!("{base}.name"),
                    format!(
                        "name {:?} also appears in settings.known_players[{first}]",
                        player.name
                    ),
                );
            }
            if player.user_agent.is_empty() && player.addresses.is_empty() {
                self.error(
                    &format!("{base}.user_agent"),
                    "list at least one user agent text or one IP address or network",
                );
            }
            self.agent_patterns(
                &format!("{base}.user_agent"),
                &player.user_agent,
                MAX_PLAYER_PATTERNS,
                MAX_PLAYER_PATTERN,
            );
            if player.addresses.len() > MAX_CLIENT_MATCHES {
                self.error(
                    &format!("{base}.addresses"),
                    format!(
                        "at most {MAX_CLIENT_MATCHES} addresses or networks per player (got {})",
                        player.addresses.len()
                    ),
                );
            }
        }
    }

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
            if client.r#match.is_empty() && client.user_agents.is_empty() {
                self.error(
                    &format!("{base}.match"),
                    "list at least one IP address or network, or one user agent text",
                );
            }
            self.agent_patterns(
                &format!("{base}.user_agents"),
                &client.user_agents,
                MAX_CLIENT_PATTERNS,
                MAX_CLIENT_PATTERN,
            );
            if client.r#match.len() > MAX_CLIENT_MATCHES {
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
