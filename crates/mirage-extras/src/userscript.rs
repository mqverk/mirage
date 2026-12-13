//! Greasemonkey/Tampermonkey-compatible userscript manager.
//!
//! Parses the `==UserScript==` metadata block, implements the real GM/Chrome
//! match-pattern grammar (`scheme://host/path`, `*` wildcards, `*.host`
//! subdomain hosts), supports `@include` globs and `/regex/` includes,
//! `@exclude`, `@run-at`, and persists installed scripts to disk.
//!
//! Injection order is deterministic: `document-start` scripts first, then
//! `document-end`, each group in installation order.

use crate::error::{ExtrasError, ExtrasResult};
use mirage_core::{Userscript, UserscriptRunAt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use url::Url;

/// A parsed `@match` pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchPattern {
    scheme: SchemePattern,
    host: HostPattern,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SchemePattern {
    Any,
    Exact(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    Any,
    Exact(String),
    /// `*.example.com`: the apex domain and every subdomain.
    Suffix(String),
}

impl MatchPattern {
    /// Parse a Chrome/GM match pattern. Ports are rejected, as in Chrome.
    pub fn parse(pattern: &str) -> ExtrasResult<Self> {
        let (scheme, rest) = pattern.split_once("://").ok_or_else(|| {
            ExtrasError::Userscript(format!("match pattern lacks scheme: {pattern}"))
        })?;
        if scheme.is_empty() {
            return Err(ExtrasError::Userscript(format!(
                "empty scheme in match pattern: {pattern}"
            )));
        }
        let scheme = match scheme {
            "*" => SchemePattern::Any,
            other => {
                let lower = other.to_ascii_lowercase();
                if !matches!(lower.as_str(), "http" | "https" | "file" | "ftp") {
                    return Err(ExtrasError::Userscript(format!(
                        "unsupported scheme {other} in match pattern"
                    )));
                }
                SchemePattern::Exact(lower)
            }
        };

        let (host, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if path.is_empty() {
            return Err(ExtrasError::Userscript(format!(
                "match pattern lacks path: {pattern}"
            )));
        }
        if host.contains(':') {
            return Err(ExtrasError::Userscript(format!(
                "ports are not allowed in match patterns: {pattern}"
            )));
        }
        let host = if host == "*" {
            HostPattern::Any
        } else if let Some(suffix) = host.strip_prefix("*.") {
            if suffix.is_empty() {
                return Err(ExtrasError::Userscript(format!(
                    "empty wildcard host in match pattern: {pattern}"
                )));
            }
            HostPattern::Suffix(suffix.to_ascii_lowercase())
        } else if host.contains('*') {
            return Err(ExtrasError::Userscript(format!(
                "wildcard only allowed as leading '*.' in host: {pattern}"
            )));
        } else {
            HostPattern::Exact(host.to_ascii_lowercase())
        };

        Ok(Self {
            scheme,
            host,
            path: path.to_string(),
        })
    }

    #[must_use]
    pub fn matches(&self, url: &Url) -> bool {
        let scheme_ok = match &self.scheme {
            SchemePattern::Any => matches!(url.scheme(), "http" | "https"),
            SchemePattern::Exact(s) => url.scheme() == s,
        };
        if !scheme_ok {
            return false;
        }
        let host = url.host_str().unwrap_or("");
        let host_ok = match &self.host {
            HostPattern::Any => true,
            HostPattern::Exact(h) => host.eq_ignore_ascii_case(h),
            HostPattern::Suffix(suffix) => {
                let lower = host.to_ascii_lowercase();
                lower == *suffix || lower.ends_with(&format!(".{suffix}"))
            }
        };
        if !host_ok {
            return false;
        }
        let path = if url.path().is_empty() {
            "/"
        } else {
            url.path()
        };
        glob_match(&self.path, path)
    }
}

/// A userscript with its full metadata, ready to inject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedScript {
    pub id: String,
    pub name: String,
    pub namespace: Option<String>,
    pub version: String,
    pub description: Option<String>,
    /// Raw `@match` patterns.
    pub matches: Vec<String>,
    /// Raw `@include` entries (globs or `/regex/`).
    pub includes: Vec<String>,
    /// Raw `@exclude` entries (globs or `/regex/`).
    pub excludes: Vec<String>,
    pub run_at: UserscriptRunAt,
    pub source: String,
    pub enabled: bool,
    /// Installation order; lower runs first within a `run-at` group.
    pub order: u64,
}

impl ParsedScript {
    /// Convert to the shared `mirage-core` descriptor.
    #[must_use]
    pub fn to_core(&self) -> Userscript {
        Userscript {
            id: self.id.clone(),
            name: self.name.clone(),
            matches: self.matches.clone(),
            source: self.source.clone(),
            enabled: self.enabled,
            run_at: self.run_at,
        }
    }

    /// Whether this script should run on `url`.
    ///
    /// `@match` and `@include` are additive; any `@exclude` vetoes.
    #[must_use]
    pub fn matches_url(&self, url: &Url) -> bool {
        if !self.enabled {
            return false;
        }
        if self.excludes.iter().any(|p| include_matches(p, url)) {
            return false;
        }
        self.matches
            .iter()
            .any(|p| MatchPattern::parse(p).is_ok_and(|m| m.matches(url)))
            || self.includes.iter().any(|p| include_matches(p, url))
    }
}

/// Parse a userscript source. Requires a `==UserScript==` block.
pub fn parse_script(id: &str, source: &str) -> ExtrasResult<ParsedScript> {
    let mut name: Option<String> = None;
    let mut namespace = None;
    let mut version = String::from("0.0.0");
    let mut description = None;
    let mut matches = Vec::new();
    let mut includes = Vec::new();
    let mut excludes = Vec::new();
    let mut run_at = UserscriptRunAt::DocumentEnd;
    let mut saw_block = false;
    let mut in_block = false;

    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line == "// ==UserScript==" {
            saw_block = true;
            in_block = true;
            continue;
        }
        if line == "// ==/UserScript==" {
            break;
        }
        if !in_block {
            continue;
        }
        let Some(rest) = line.strip_prefix("// @") else {
            continue;
        };
        let (key, value) = match rest.split_once(char::is_whitespace) {
            Some((k, v)) => (k.to_ascii_lowercase(), v.trim().to_string()),
            None => (rest.to_ascii_lowercase(), String::new()),
        };
        match key.as_str() {
            "name" => name = Some(value),
            "namespace" => namespace = Some(value),
            "version" => version = value,
            "description" => description = Some(value),
            "match" => {
                MatchPattern::parse(&value)?;
                matches.push(value);
            }
            "include" => includes.push(value),
            "exclude" => excludes.push(value),
            "run-at" => {
                run_at = match value.as_str() {
                    "document-start" => UserscriptRunAt::DocumentStart,
                    "document-end" | "document-idle" | "document-body" => {
                        UserscriptRunAt::DocumentEnd
                    }
                    other => {
                        return Err(ExtrasError::Userscript(format!(
                            "unknown @run-at value: {other}"
                        )))
                    }
                }
            }
            _ => {}
        }
    }

    if !saw_block {
        return Err(ExtrasError::Userscript(
            "missing // ==UserScript== metadata block".into(),
        ));
    }
    let name = name.ok_or_else(|| ExtrasError::Userscript("missing @name".into()))?;
    if matches.is_empty() && includes.is_empty() {
        return Err(ExtrasError::Userscript(
            "script has no @match or @include".into(),
        ));
    }

    Ok(ParsedScript {
        id: id.to_string(),
        name,
        namespace,
        version,
        description,
        matches,
        includes,
        excludes,
        run_at,
        source: source.to_string(),
        enabled: true,
        order: 0,
    })
}

/// Persistent userscript store backed by one JSON file.
#[derive(Debug)]
pub struct ScriptManager {
    dir: PathBuf,
    scripts: Vec<ParsedScript>,
    next_order: u64,
}

impl ScriptManager {
    #[must_use]
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
            scripts: Vec::new(),
            next_order: 0,
        }
    }

    fn store_path(&self) -> PathBuf {
        self.dir.join("userscripts.json")
    }

    /// Load scripts from disk. A missing file is an empty store.
    pub fn load(&mut self) -> ExtrasResult<usize> {
        let path = self.store_path();
        if !path.exists() {
            self.scripts.clear();
            self.next_order = 0;
            return Ok(0);
        }
        let data = fs::read_to_string(&path)?;
        let mut scripts: Vec<ParsedScript> = serde_json::from_str(&data)
            .map_err(|e| ExtrasError::Userscript(format!("corrupt script store: {e}")))?;
        scripts.sort_by_key(|s| s.order);
        self.next_order = scripts.iter().map(|s| s.order + 1).max().unwrap_or(0);
        self.scripts = scripts;
        Ok(self.scripts.len())
    }

    pub fn save(&self) -> ExtrasResult<()> {
        fs::create_dir_all(&self.dir)?;
        let data = serde_json::to_string_pretty(&self.scripts)
            .map_err(|e| ExtrasError::Userscript(format!("serialize: {e}")))?;
        let tmp = self.store_path().with_extension("json.tmp");
        fs::write(&tmp, data)?;
        fs::rename(&tmp, self.store_path())?;
        Ok(())
    }

    /// Parse and install a script, assigning a stable id and order.
    pub fn install(&mut self, source: &str) -> ExtrasResult<String> {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        let id = format!("{:016x}", hasher.finish());
        let mut script = parse_script(&id, source)?;
        script.order = self.next_order;
        self.next_order += 1;
        self.scripts.retain(|s| s.id != id);
        self.scripts.push(script);
        self.save()?;
        Ok(id)
    }

    pub fn add(&mut self, mut script: ParsedScript) -> ExtrasResult<()> {
        script.order = self.next_order;
        self.next_order += 1;
        self.scripts.retain(|s| s.id != script.id);
        self.scripts.push(script);
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> ExtrasResult<bool> {
        let before = self.scripts.len();
        self.scripts.retain(|s| s.id != id);
        let removed = self.scripts.len() != before;
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> ExtrasResult<bool> {
        let Some(script) = self.scripts.iter_mut().find(|s| s.id == id) else {
            return Ok(false);
        };
        script.enabled = enabled;
        self.save()?;
        Ok(true)
    }

    #[must_use]
    pub fn scripts(&self) -> &[ParsedScript] {
        &self.scripts
    }

    /// Scripts to inject into `url`, in execution order.
    #[must_use]
    pub fn scripts_for_url(&self, url: &Url) -> Vec<&ParsedScript> {
        let mut selected: Vec<&ParsedScript> =
            self.scripts.iter().filter(|s| s.matches_url(url)).collect();
        selected.sort_by_key(|s| {
            let phase = match s.run_at {
                UserscriptRunAt::DocumentStart => 0u8,
                UserscriptRunAt::DocumentEnd => 1u8,
            };
            (phase, s.order)
        });
        selected
    }
}

/// Match an `@include`/`@exclude` entry against a URL.
fn include_matches(pattern: &str, url: &Url) -> bool {
    let url_str = url.as_str();
    if pattern.len() > 2 && pattern.starts_with('/') && pattern.ends_with('/') {
        return Regex::new(&pattern[1..pattern.len() - 1]).is_ok_and(|re| re.is_match(url_str));
    }
    let glob = if pattern.contains("://") {
        pattern.to_string()
    } else if pattern.starts_with('/') {
        format!("*://*{pattern}")
    } else {
        format!("*://{pattern}")
    };
    glob_match(&glob, url_str)
}

/// Anchored glob match where `*` matches any run of characters.
fn glob_match(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let mut pos = 0usize;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if !text[pos..].starts_with(part) {
                return false;
            }
            pos += part.len();
        } else if idx == parts.len() - 1 {
            return text.len() >= pos + part.len() && text[pos..].ends_with(part);
        } else {
            match text[pos..].find(part) {
                Some(found) => pos += found + part.len(),
                None => return false,
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn script(source: &str) -> ParsedScript {
        parse_script("test", source).unwrap()
    }

    const SAMPLE: &str = r#"
// ==UserScript==
// @name         Example Enhancer
// @namespace    https://example.org
// @version      1.2.3
// @description  Makes example better
// @match        https://example.com/*
// @match        https://*.example.org/docs/*
// @include      https://news.example.net/*
// @exclude      https://example.com/private/*
// @run-at       document-start
// ==/UserScript==
console.log("hi");
"#;

    #[test]
    fn parses_all_headers() {
        let s = script(SAMPLE);
        assert_eq!(s.name, "Example Enhancer");
        assert_eq!(s.version, "1.2.3");
        assert_eq!(s.namespace.as_deref(), Some("https://example.org"));
        assert_eq!(s.description.as_deref(), Some("Makes example better"));
        assert_eq!(s.matches.len(), 2);
        assert_eq!(s.includes.len(), 1);
        assert_eq!(s.excludes.len(), 1);
        assert_eq!(s.run_at, UserscriptRunAt::DocumentStart);
        assert_eq!(s.to_core().name, "Example Enhancer");
    }

    #[test]
    fn rejects_missing_block_and_missing_targets() {
        assert!(parse_script("x", "console.log(1)").is_err());
        let no_targets = "// ==UserScript==\n// @name X\n// ==/UserScript==\n";
        assert!(parse_script("x", no_targets).is_err());
    }

    #[test]
    fn match_pattern_exact_host_and_path() {
        let p = MatchPattern::parse("https://example.com/foo/*").unwrap();
        assert!(p.matches(&u("https://example.com/foo/bar")));
        assert!(p.matches(&u("https://example.com/foo/")));
        assert!(!p.matches(&u("https://example.com/other/bar")));
        assert!(!p.matches(&u("http://example.com/foo/bar")));
        assert!(!p.matches(&u("https://sub.example.com/foo/bar")));
    }

    #[test]
    fn match_pattern_subdomain_wildcard_includes_apex() {
        let p = MatchPattern::parse("https://*.example.com/*").unwrap();
        assert!(p.matches(&u("https://example.com/")));
        assert!(p.matches(&u("https://docs.example.com/a")));
        assert!(p.matches(&u("https://a.b.example.com/a")));
        assert!(!p.matches(&u("https://example.org/")));
        assert!(!p.matches(&u("https://notexample.com/")));
    }

    #[test]
    fn match_pattern_scheme_wildcard_and_query_ignored() {
        let p = MatchPattern::parse("*://example.com/path*").unwrap();
        assert!(p.matches(&u("http://example.com/path")));
        assert!(p.matches(&u("https://example.com/path?q=1")));
        assert!(!p.matches(&u("ftp://example.com/path")));
    }

    #[test]
    fn match_pattern_rejects_invalid_forms() {
        assert!(MatchPattern::parse("example.com/*").is_err());
        assert!(MatchPattern::parse("https://example.com").is_err());
        assert!(MatchPattern::parse("https://example.com:8080/*").is_err());
        assert!(MatchPattern::parse("https://foo.*.com/*").is_err());
        assert!(MatchPattern::parse("gopher://example.com/*").is_err());
    }

    #[test]
    fn include_globs_and_regex() {
        assert!(include_matches(
            "https://example.net/*",
            &u("https://example.net/a")
        ));
        assert!(include_matches(
            "example.net/*",
            &u("https://example.net/a")
        ));
        assert!(include_matches(
            "/^https:\\/\\/example\\.net\\//",
            &u("https://example.net/a")
        ));
        assert!(!include_matches(
            "https://other.net/*",
            &u("https://example.net/a")
        ));
    }

    #[test]
    fn exclude_vetoes_match() {
        let s = script(SAMPLE);
        assert!(s.matches_url(&u("https://example.com/public")));
        assert!(!s.matches_url(&u("https://example.com/private/x")));
        assert!(s.matches_url(&u("https://docs.example.org/docs/a")));
        assert!(s.matches_url(&u("https://news.example.net/story")));
        assert!(!s.matches_url(&u("https://unrelated.test/")));
    }

    #[test]
    fn manager_persists_and_orders_by_run_at() {
        let dir = std::env::temp_dir().join(format!(
            "mirage-userscripts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut mgr = ScriptManager::new(&dir);
        let end = "// ==UserScript==\n// @name End\n// @match https://example.com/*\n// ==/UserScript==\n";
        let start = "// ==UserScript==\n// @name Start\n// @match https://example.com/*\n// @run-at document-start\n// ==/UserScript==\n";
        let end_id = mgr.install(end).unwrap();
        let start_id = mgr.install(start).unwrap();
        assert_ne!(end_id, start_id);

        let mut reloaded = ScriptManager::new(&dir);
        assert_eq!(reloaded.load().unwrap(), 2);
        let ordered = reloaded.scripts_for_url(&u("https://example.com/page"));
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].name, "Start");
        assert_eq!(ordered[1].name, "End");

        assert!(reloaded.set_enabled(&start_id, false).unwrap());
        assert_eq!(
            reloaded.scripts_for_url(&u("https://example.com/")).len(),
            1
        );
        assert!(reloaded.remove(&end_id).unwrap());
        assert_eq!(reloaded.scripts().len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn glob_edges() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("a*b*c", "axxbyy"));
        assert!(glob_match("abc", "abc"));
        assert!(!glob_match("abc", "abcd"));
        assert!(glob_match("*/foo/*", "https://x/foo/bar"));
    }
}
