use crate::error::ExtrasResult;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VimCommand {
    ScrollUp,
    ScrollDown,
    GoToTop,
    GoToBottom,
    GoForward,
    GoBack,
    NextTab,
    PrevTab,
    Find,
    Escape,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VimState {
    Normal,
    Insert,
    Visual,
    Find(String),
}

#[derive(Debug, Clone)]
pub struct VimKeyState {
    current_sequence: Vec<char>,
    state: VimState,
    last_command: Option<VimCommand>,
}

impl VimKeyState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            current_sequence: Vec::new(),
            state: VimState::Normal,
            last_command: None,
        }
    }

    /// Process a key press and return any completed command.
    pub fn process_key(&mut self, key: char) -> Option<VimCommand> {
        match self.state {
            VimState::Normal => {
                self.current_sequence.push(key);
                let cmd = self.parse_command();
                if cmd.is_some() {
                    self.current_sequence.clear();
                }
                cmd
            }
            VimState::Find(pattern) => {
                if key == '\n' {
                    let cmd = self.parse_command();
                    self.state = VimState::Normal;
                    self.current_sequence.clear();
                    cmd
                } else {
                    self.state = VimState::Find(format!("{}{}", pattern, key));
                    None
                }
            }
            _ => None,
        }
    }

    /// Parse current key sequence into a command.
    fn parse_command(&self) -> Option<VimCommand> {
        let seq: String = self.current_sequence.iter().collect();
        match seq.as_str() {
            "j" => Some(VimCommand::ScrollDown),
            "k" => Some(VimCommand::ScrollUp),
            "gg" => Some(VimCommand::GoToTop),
            "G" => Some(VimCommand::GoToBottom),
            "gt" => Some(VimCommand::NextTab),
            "gT" => Some(VimCommand::PrevTab),
            "/" => {
                self.state = VimState::Find(String::new());
                None
            }
            "i" => {
                self.state = VimState::Insert;
                None
            }
            "Esc" | "C-c" => Some(VimCommand::Escape),
            _ => None,
        }
    }
}

/// Generate hint labels for link navigation (home-row labels, no collisions).
pub fn generate_hint_labels(elements: &[String]) -> Vec<String> {
    let home_row = "asdfghjkl";
    let mut labels = Vec::new();
    let mut used = HashMap::new();

    for element in elements {
        let label = element
            .chars()
            .filter(|c| home_row.contains(*c))
            .take(2)
            .collect::<String>();

        if label.is_empty() {
            labels.push("".to_string());
            continue;
        }

        // Ensure no collisions
        let mut final_label = label.clone();
        let mut suffix = 0;
        while used.contains_key(&final_label) {
            suffix += 1;
            final_label = format!("{}{}", label, suffix);
        }

        used.insert(final_label.clone(), true);
        labels.push(final_label);
    }

    labels
}

/// Markdown scratchpad persisted to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scratchpad {
    pub workspace: String,
    pub markdown: String,
    pub updated_at_unix: u64,
}

impl Scratchpad {
    pub fn new(workspace: String) -> Self {
        Self {
            workspace,
            markdown: String::new(),
            updated_at_unix: 0,
        }
    }

    pub fn add_line(&mut self, line: &str) {
        self.markdown.push_str(line);
        self.markdown.push('\n');
        self.updated_at_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
    }
}
