//! Forced dark mode stylesheet generator.
//!
//! Two layers:
//!
//! 1. **Filter layer** — inverts lightness on the root while rotating hue by
//!    180 degrees, which keeps hues approximately stable (the classic
//!    `invert(1) hue-rotate(180deg)` pair). Media elements are inverted a
//!    second time so photos and video keep their original colours.
//! 2. **Variable-override layer** — CSS custom properties plus explicit
//!    overrides for form controls, links and selection, so pages that ignore
//!    the filter still get readable contrast.
//!
//! Application is per-domain: a global switch, an explicit enable list and an
//! exclusion list. Exclusions always win.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DarkModeConfig {
    /// Master switch. When false, only domains in `enabled_domains` get dark
    /// mode.
    pub enabled: bool,
    /// Domains that get dark mode even when the master switch is off.
    pub enabled_domains: Vec<String>,
    /// Domains that never get dark mode.
    pub excluded_domains: Vec<String>,
    /// Root background colour.
    pub background: String,
    /// Default text colour.
    pub text: String,
    /// Link colour.
    pub link: String,
    /// Strength of the root inversion, 0.0..=1.0.
    pub invert_strength: f32,
}

impl Default for DarkModeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            enabled_domains: Vec::new(),
            excluded_domains: Vec::new(),
            background: "#121212".into(),
            text: "#e6e6e6".into(),
            link: "#8ab4f8".into(),
            invert_strength: 1.0,
        }
    }
}

impl DarkModeConfig {
    /// Whether dark mode should be injected for `domain`.
    ///
    /// Entries match the domain itself and any subdomain. Exclusions are
    /// checked first.
    #[must_use]
    pub fn should_apply(&self, domain: &str) -> bool {
        let domain = normalize_domain(domain);
        if self
            .excluded_domains
            .iter()
            .any(|entry| domain_matches(entry, &domain))
        {
            return false;
        }
        if self.enabled {
            return true;
        }
        self.enabled_domains
            .iter()
            .any(|entry| domain_matches(entry, &domain))
    }

    /// Stylesheet for `domain`, or `None` when dark mode does not apply.
    #[must_use]
    pub fn css_for_domain(&self, domain: &str) -> Option<String> {
        self.should_apply(domain).then(|| self.generate_css())
    }

    /// Build the full stylesheet. Always non-empty.
    ///
    /// The filter layer inverts a white base, so the rendered result is dark
    /// without double-inverting the colours we set. The variable layer is
    /// scoped to `html.mirage-vars`, which the engine adds when it turns the
    /// filter off for a page that already honours `prefers-color-scheme`.
    #[must_use]
    pub fn generate_css(&self) -> String {
        let invert = self.invert_strength.clamp(0.0, 1.0);
        format!(
            r#"/* Mirage forced dark mode */
:root {{
  color-scheme: dark !important;
  --mirage-bg: {bg};
  --mirage-fg: {fg};
  --mirage-link: {link};
  --mirage-surface: color-mix(in srgb, {bg} 88%, white);
  --mirage-border: color-mix(in srgb, {fg} 24%, transparent);
}}
html {{
  background-color: #ffffff !important;
  filter: invert({invert}) hue-rotate(180deg);
}}
body {{
  background-color: #ffffff !important;
}}
img, picture, video, canvas, svg, iframe, embed, object {{
  filter: invert({invert}) hue-rotate(180deg) !important;
}}
html.mirage-vars {{
  filter: none !important;
  background-color: var(--mirage-bg) !important;
}}
html.mirage-vars body {{
  background-color: var(--mirage-bg) !important;
  color: var(--mirage-fg) !important;
}}
html.mirage-vars a, html.mirage-vars a:visited {{
  color: var(--mirage-link) !important;
}}
html.mirage-vars input, html.mirage-vars textarea, html.mirage-vars select,
html.mirage-vars button, html.mirage-vars dialog, html.mirage-vars [role="dialog"] {{
  background-color: var(--mirage-surface) !important;
  color: var(--mirage-fg) !important;
  border-color: var(--mirage-border) !important;
}}
::selection {{
  background-color: var(--mirage-link) !important;
  color: var(--mirage-bg) !important;
}}
@media print {{
  html {{ filter: none !important; }}
}}
"#,
            bg = self.background,
            fg = self.text,
            link = self.link,
            invert = invert
        )
    }
}

/// Lowercase, strip scheme/port/path and a leading `www.`.
fn normalize_domain(domain: &str) -> String {
    let mut d = domain.trim().to_ascii_lowercase();
    if let Some((_, rest)) = d.split_once("://") {
        d = rest.to_string();
    }
    d = d
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_string();
    d.strip_prefix("www.").unwrap_or(&d).to_string()
}

fn domain_matches(entry: &str, domain: &str) -> bool {
    let entry = normalize_domain(entry);
    if entry.is_empty() {
        return false;
    }
    domain == entry || domain.ends_with(&format!(".{entry}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_css_is_non_empty_and_has_expected_selectors() {
        let css = DarkModeConfig::default().generate_css();
        assert!(!css.trim().is_empty());
        for needle in [
            ":root",
            "html {",
            "body {",
            "img, picture, video, canvas, svg",
            "hue-rotate(180deg)",
            "--mirage-bg",
            "!important",
            "::selection",
        ] {
            assert!(css.contains(needle), "missing {needle} in:\n{css}");
        }
    }

    #[test]
    fn invert_strength_is_clamped() {
        let mut cfg = DarkModeConfig::default();
        cfg.invert_strength = 5.0;
        assert!(cfg.generate_css().contains("invert(1)"));
        cfg.invert_strength = -1.0;
        assert!(cfg.generate_css().contains("invert(0)"));
    }

    #[test]
    fn global_switch_and_exclusions() {
        let mut cfg = DarkModeConfig::default();
        cfg.excluded_domains = vec!["bank.example".into()];
        assert!(cfg.should_apply("news.example"));
        assert!(!cfg.should_apply("bank.example"));
        assert!(!cfg.should_apply("secure.bank.example"));
        assert!(cfg.css_for_domain("bank.example").is_none());
        assert!(cfg.css_for_domain("news.example").is_some());
    }

    #[test]
    fn disabled_globally_uses_enable_list() {
        let mut cfg = DarkModeConfig::default();
        cfg.enabled = false;
        cfg.enabled_domains = vec!["docs.example".into()];
        assert!(!cfg.should_apply("news.example"));
        assert!(cfg.should_apply("docs.example"));
        assert!(cfg.should_apply("https://sub.docs.example:8443/page"));
        assert!(cfg.css_for_domain("docs.example").is_some());
    }

    #[test]
    fn domain_normalization_handles_urls_and_www() {
        assert_eq!(
            normalize_domain("https://WWW.Example.COM:443/a?b"),
            "example.com"
        );
        assert!(domain_matches("example.com", "example.com"));
        assert!(domain_matches("example.com", "a.example.com"));
        assert!(!domain_matches("example.com", "notexample.com"));
    }
}
