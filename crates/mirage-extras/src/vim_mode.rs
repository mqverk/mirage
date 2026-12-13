//! Vim-style keyboard engine.
//!
//! The engine is a pure state machine: it consumes [`Key`] events and emits
//! typed [`Action`]s. It never touches the DOM or the browser; the UI layer is
//! responsible for executing actions and for supplying hint labels when it
//! receives [`Action::LinkHints`].

use serde::{Deserialize, Serialize};

/// A keyboard event relevant to vim navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Esc,
    Enter,
    Backspace,
    Ctrl(char),
}

/// A typed browser action produced by the key engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Scroll { down: bool, lines: u32 },
    ScrollPage { down: bool, pages: u32 },
    GoToTop,
    GoToBottom,
    NextTab { count: u32 },
    PrevTab { count: u32 },
    GoToTab(u32),
    LinkHints { new_tab: bool },
    HintSelected { label: String },
    Search { query: String, backwards: bool },
    SearchNext { backwards: bool },
    EnterInsert,
    Escape,
    GoBack,
    GoForward,
    Reload,
    CloseTab,
    CopyUrl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Hint,
    Search { backwards: bool },
}

const MAX_COUNT: u32 = 9_999;
const HINT_ALPHABET: [char; 9] = ['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l'];

#[derive(Debug, Clone)]
pub struct VimEngine {
    mode: Mode,
    count: Option<u32>,
    pending_g: bool,
    hint_labels: Vec<String>,
    hint_buffer: String,
    search_query: String,
    last_search: Option<(String, bool)>,
}

impl Default for VimEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl VimEngine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            mode: Mode::Normal,
            count: None,
            pending_g: false,
            hint_labels: Vec::new(),
            hint_buffer: String::new(),
            search_query: String::new(),
            last_search: None,
        }
    }

    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The count being typed, for the UI's pending-command indicator.
    #[must_use]
    pub fn pending_count(&self) -> Option<u32> {
        self.count
    }

    #[must_use]
    pub fn hint_buffer(&self) -> &str {
        &self.hint_buffer
    }

    #[must_use]
    pub fn search_query(&self) -> &str {
        &self.search_query
    }

    /// Enter hint mode with labels produced by [`generate_hint_labels`].
    pub fn begin_hint_mode(&mut self, labels: Vec<String>) {
        self.mode = Mode::Hint;
        self.hint_labels = labels;
        self.hint_buffer.clear();
        self.count = None;
        self.pending_g = false;
    }

    /// Feed one key event, returning the actions it completed (usually zero or
    /// one; a vector keeps the API open for multi-action bindings).
    pub fn feed(&mut self, key: Key) -> Vec<Action> {
        match self.mode {
            Mode::Insert => self.feed_insert(key),
            Mode::Hint => self.feed_hint(key),
            Mode::Search { backwards } => self.feed_search(key, backwards),
            Mode::Normal => self.feed_normal(key),
        }
    }

    fn feed_insert(&mut self, key: Key) -> Vec<Action> {
        if key == Key::Esc {
            self.mode = Mode::Normal;
            vec![Action::Escape]
        } else {
            Vec::new()
        }
    }

    fn feed_hint(&mut self, key: Key) -> Vec<Action> {
        match key {
            Key::Esc => {
                self.exit_hint();
                vec![Action::Escape]
            }
            Key::Backspace => {
                self.hint_buffer.pop();
                Vec::new()
            }
            Key::Char(c) => {
                self.hint_buffer.push(c.to_ascii_lowercase());
                if let Some(label) = self
                    .hint_labels
                    .iter()
                    .find(|label| label.as_str() == self.hint_buffer)
                    .cloned()
                {
                    self.exit_hint();
                    vec![Action::HintSelected { label }]
                } else if !self
                    .hint_labels
                    .iter()
                    .any(|label| label.starts_with(&self.hint_buffer))
                {
                    // Dead end: no label has this prefix.
                    self.exit_hint();
                    Vec::new()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn exit_hint(&mut self) {
        self.mode = Mode::Normal;
        self.hint_labels.clear();
        self.hint_buffer.clear();
    }

    fn feed_search(&mut self, key: Key, backwards: bool) -> Vec<Action> {
        match key {
            Key::Esc => {
                self.mode = Mode::Normal;
                self.search_query.clear();
                vec![Action::Escape]
            }
            Key::Enter => {
                let query = std::mem::take(&mut self.search_query);
                self.mode = Mode::Normal;
                if query.is_empty() {
                    match self.last_search.clone() {
                        Some((query, backwards)) => vec![Action::Search { query, backwards }],
                        None => Vec::new(),
                    }
                } else {
                    self.last_search = Some((query.clone(), backwards));
                    vec![Action::Search { query, backwards }]
                }
            }
            Key::Backspace => {
                self.search_query.pop();
                Vec::new()
            }
            Key::Char(c) => {
                self.search_query.push(c);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn feed_normal(&mut self, key: Key) -> Vec<Action> {
        // Count prefix: digits accumulate, except a leading 0 (which has no
        // meaning without a count).
        if let Key::Char(c) = key {
            if c.is_ascii_digit() && !(c == '0' && self.count.is_none()) {
                let digit = c.to_digit(10).unwrap_or(0);
                let next = self.count.unwrap_or(0).saturating_mul(10) + digit;
                self.count = Some(next.min(MAX_COUNT));
                return Vec::new();
            }
        }

        if self.pending_g {
            self.pending_g = false;
            let count = self.count.unwrap_or(1);
            self.count = None;
            return match key {
                Key::Char('g') => vec![Action::GoToTop],
                Key::Char('t') => vec![Action::NextTab { count }],
                Key::Char('T') => vec![Action::PrevTab { count }],
                Key::Esc => vec![Action::Escape],
                _ => Vec::new(),
            };
        }

        let count = self.count.unwrap_or(1);
        let has_count = self.count.is_some();
        self.count = None;

        match key {
            Key::Char('j') => vec![Action::Scroll {
                down: true,
                lines: count,
            }],
            Key::Char('k') => vec![Action::Scroll {
                down: false,
                lines: count,
            }],
            Key::Char('d') => vec![Action::ScrollPage {
                down: true,
                pages: count,
            }],
            Key::Char('u') => vec![Action::ScrollPage {
                down: false,
                pages: count,
            }],
            Key::Char('g') => {
                // Keep the count for `3gg` / `3gt`.
                self.count = has_count.then_some(count);
                self.pending_g = true;
                Vec::new()
            }
            Key::Char('G') => {
                if has_count {
                    vec![Action::GoToTab(count)]
                } else {
                    vec![Action::GoToBottom]
                }
            }
            Key::Char('t') => vec![Action::NextTab { count }],
            Key::Char('T') => vec![Action::PrevTab { count }],
            Key::Char('f') => vec![Action::LinkHints { new_tab: false }],
            Key::Char('F') => vec![Action::LinkHints { new_tab: true }],
            Key::Char('/') => {
                self.mode = Mode::Search { backwards: false };
                self.search_query.clear();
                Vec::new()
            }
            Key::Char('?') => {
                self.mode = Mode::Search { backwards: true };
                self.search_query.clear();
                Vec::new()
            }
            Key::Char('n') => vec![Action::SearchNext { backwards: false }],
            Key::Char('N') => vec![Action::SearchNext { backwards: true }],
            Key::Char('i') => {
                self.mode = Mode::Insert;
                vec![Action::EnterInsert]
            }
            Key::Char('H') => vec![Action::GoBack],
            Key::Char('L') => vec![Action::GoForward],
            Key::Char('r') => vec![Action::Reload],
            Key::Char('x') => vec![Action::CloseTab],
            Key::Char('y') => vec![Action::CopyUrl],
            Key::Esc => vec![Action::Escape],
            Key::Ctrl('d') => vec![Action::ScrollPage {
                down: true,
                pages: 1,
            }],
            Key::Ctrl('u') => vec![Action::ScrollPage {
                down: false,
                pages: 1,
            }],
            Key::Ctrl('f') => vec![Action::ScrollPage {
                down: true,
                pages: 1,
            }],
            Key::Ctrl('b') => vec![Action::ScrollPage {
                down: false,
                pages: 1,
            }],
            Key::Ctrl('c') => vec![Action::Escape],
            _ => Vec::new(),
        }
    }
}

/// Generate fixed-width home-row hint labels for `count` links.
///
/// Labels are bijective base-9 over `asdfghjkl`, so every label has the same
/// width and no two labels collide.
#[must_use]
pub fn generate_hint_labels(count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let base = HINT_ALPHABET.len();
    let mut width = 1usize;
    let mut capacity = base;
    while capacity < count {
        width += 1;
        capacity = capacity.saturating_mul(base);
    }

    (0..count)
        .map(|index| {
            let mut n = index;
            let mut label = vec![HINT_ALPHABET[0]; width];
            for slot in (0..width).rev() {
                label[slot] = HINT_ALPHABET[n % base];
                n /= base;
            }
            label.into_iter().collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(engine: &mut VimEngine, seq: &str) -> Vec<Action> {
        let mut out = Vec::new();
        for ch in seq.chars() {
            out.extend(engine.feed(Key::Char(ch)));
        }
        out
    }

    #[test]
    fn j_and_k_scroll_one_line() {
        let mut engine = VimEngine::new();
        assert_eq!(
            engine.feed(Key::Char('j')),
            vec![Action::Scroll {
                down: true,
                lines: 1
            }]
        );
        assert_eq!(
            engine.feed(Key::Char('k')),
            vec![Action::Scroll {
                down: false,
                lines: 1
            }]
        );
    }

    #[test]
    fn count_prefix_multiplies_motion() {
        let mut engine = VimEngine::new();
        assert_eq!(
            keys(&mut engine, "3j"),
            vec![Action::Scroll {
                down: true,
                lines: 3
            }]
        );
        assert_eq!(
            keys(&mut engine, "12k"),
            vec![Action::Scroll {
                down: false,
                lines: 12
            }]
        );
        assert_eq!(engine.pending_count(), None);
    }

    #[test]
    fn gg_and_shift_g() {
        let mut engine = VimEngine::new();
        assert_eq!(keys(&mut engine, "gg"), vec![Action::GoToTop]);
        assert_eq!(engine.feed(Key::Char('G')), vec![Action::GoToBottom]);
        assert_eq!(keys(&mut engine, "5G"), vec![Action::GoToTab(5)]);
    }

    #[test]
    fn gt_and_shift_gt_switch_tabs() {
        let mut engine = VimEngine::new();
        assert_eq!(keys(&mut engine, "gt"), vec![Action::NextTab { count: 1 }]);
        assert_eq!(keys(&mut engine, "3gT"), vec![Action::PrevTab { count: 3 }]);
        assert_eq!(
            engine.feed(Key::Char('t')),
            vec![Action::NextTab { count: 1 }]
        );
    }

    #[test]
    fn invalid_key_clears_pending_count() {
        let mut engine = VimEngine::new();
        assert_eq!(keys(&mut engine, "3z"), Vec::<Action>::new());
        assert_eq!(engine.pending_count(), None);
        assert_eq!(
            engine.feed(Key::Char('j')),
            vec![Action::Scroll {
                down: true,
                lines: 1
            }]
        );
    }

    #[test]
    fn invalid_g_sequence_is_dropped() {
        let mut engine = VimEngine::new();
        assert_eq!(keys(&mut engine, "gz"), Vec::<Action>::new());
        assert_eq!(engine.mode(), Mode::Normal);
        assert_eq!(
            engine.feed(Key::Char('j')),
            vec![Action::Scroll {
                down: true,
                lines: 1
            }]
        );
    }

    #[test]
    fn search_mode_collects_query_and_repeats() {
        let mut engine = VimEngine::new();
        assert_eq!(keys(&mut engine, "/rust"), Vec::<Action>::new());
        assert_eq!(engine.mode(), Mode::Search { backwards: false });
        assert_eq!(
            engine.feed(Key::Enter),
            vec![Action::Search {
                query: "rust".into(),
                backwards: false
            }]
        );
        assert_eq!(engine.mode(), Mode::Normal);
        assert_eq!(
            engine.feed(Key::Char('n')),
            vec![Action::SearchNext { backwards: false }]
        );
        assert_eq!(
            engine.feed(Key::Char('N')),
            vec![Action::SearchNext { backwards: true }]
        );
    }

    #[test]
    fn search_backspace_and_escape() {
        let mut engine = VimEngine::new();
        keys(&mut engine, "/abc");
        engine.feed(Key::Backspace);
        assert_eq!(engine.search_query(), "ab");
        assert_eq!(engine.feed(Key::Esc), vec![Action::Escape]);
        assert_eq!(engine.mode(), Mode::Normal);
        assert_eq!(engine.search_query(), "");
    }

    #[test]
    fn empty_search_repeats_last_query() {
        let mut engine = VimEngine::new();
        keys(&mut engine, "/needle");
        engine.feed(Key::Enter);
        keys(&mut engine, "/");
        assert_eq!(
            engine.feed(Key::Enter),
            vec![Action::Search {
                query: "needle".into(),
                backwards: false
            }]
        );
    }

    #[test]
    fn hint_mode_selects_and_rejects() {
        let mut engine = VimEngine::new();
        assert_eq!(
            engine.feed(Key::Char('f')),
            vec![Action::LinkHints { new_tab: false }]
        );
        engine.begin_hint_mode(vec!["a".into(), "s".into(), "df".into()]);
        assert_eq!(engine.mode(), Mode::Hint);
        assert_eq!(
            engine.feed(Key::Char('s')),
            vec![Action::HintSelected { label: "s".into() }]
        );
        assert_eq!(engine.mode(), Mode::Normal);

        engine.begin_hint_mode(vec!["df".into()]);
        assert_eq!(engine.feed(Key::Char('d')), Vec::<Action>::new());
        assert_eq!(engine.hint_buffer(), "d");
        assert_eq!(
            engine.feed(Key::Char('f')),
            vec![Action::HintSelected { label: "df".into() }]
        );

        engine.begin_hint_mode(vec!["a".into()]);
        assert_eq!(engine.feed(Key::Char('z')), Vec::<Action>::new());
        assert_eq!(engine.mode(), Mode::Normal);
    }

    #[test]
    fn insert_mode_escape_returns_to_normal() {
        let mut engine = VimEngine::new();
        assert_eq!(engine.feed(Key::Char('i')), vec![Action::EnterInsert]);
        assert_eq!(engine.mode(), Mode::Insert);
        assert_eq!(engine.feed(Key::Char('j')), Vec::<Action>::new());
        assert_eq!(engine.feed(Key::Esc), vec![Action::Escape]);
        assert_eq!(engine.mode(), Mode::Normal);
    }

    #[test]
    fn ctrl_keys_page_scroll() {
        let mut engine = VimEngine::new();
        assert_eq!(
            engine.feed(Key::Ctrl('d')),
            vec![Action::ScrollPage {
                down: true,
                pages: 1
            }]
        );
        assert_eq!(
            engine.feed(Key::Ctrl('u')),
            vec![Action::ScrollPage {
                down: false,
                pages: 1
            }]
        );
    }

    #[test]
    fn hint_labels_are_unique_fixed_width_home_row() {
        let labels = generate_hint_labels(100);
        assert_eq!(labels.len(), 100);
        let width = labels[0].chars().count();
        assert!(width >= 2);
        for label in &labels {
            assert_eq!(label.chars().count(), width);
            assert!(label.chars().all(|c| HINT_ALPHABET.contains(&c)));
        }
        let unique: std::collections::HashSet<_> = labels.iter().collect();
        assert_eq!(unique.len(), labels.len());
        assert_eq!(generate_hint_labels(0), Vec::<String>::new());
        assert_eq!(generate_hint_labels(1), vec!["a".to_string()]);
    }
}
