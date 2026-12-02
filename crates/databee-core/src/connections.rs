//! Connection profiles (`connections.toml`), kept outside the project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use databee_adapter::Dialect;
use databee_model::{Diagnostic, Severity};
use serde::{Deserialize, Serialize};

use crate::CoreError;

pub const PROFILE_FILE: &str = "connections.toml";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// `postgres`, `mysql`, `sqlite` or `mongodb`; taken from the URL scheme if missing.
    #[serde(default)]
    pub dialect: Option<Dialect>,
    pub url: String,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize)]
struct ProfileFile {
    #[serde(default)]
    connections: BTreeMap<String, Profile>,
}

/// `$DATABEE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/databee`, else `~/.config/databee`.
pub fn config_dir() -> Result<PathBuf, CoreError> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(dir) = var("DATABEE_CONFIG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = var("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(dir).join("databee"));
    }
    match var("HOME") {
        Some(home) => Ok(PathBuf::from(home).join(".config").join("databee")),
        None => Err(CoreError::Config(
            "cannot locate the configuration directory; set DATABEE_CONFIG_DIR".to_owned(),
        )),
    }
}

/// Loads all profiles; a missing file means no profiles.
pub fn load_profiles(dir: &Path) -> Result<BTreeMap<String, Profile>, CoreError> {
    let path = dir.join(PROFILE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => {
            return Err(CoreError::Config(format!(
                "cannot read {}: {e}",
                path.display()
            )));
        }
    };
    // The parse error never repeats the document, so secrets stay out of it.
    let file: ProfileFile = toml::from_str(&text)
        .map_err(|e| CoreError::Config(format!("invalid {}: {}", path.display(), e.message())))?;
    Ok(file.connections)
}

/// A connection ready to be opened.
#[derive(Clone)]
pub struct Resolved {
    /// Name used for snapshot files.
    pub name: String,
    pub dialect: Dialect,
    pub url: String,
    pub password: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl Resolved {
    /// Removes every known secret from `message`.
    pub fn scrub(&self, message: &str) -> String {
        let mut out = message.replace(&self.url, &redact_url(&self.url));
        for secret in [self.password.clone(), url_password(&self.url)]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
        {
            out = out.replace(&secret, "***");
        }
        out
    }
}

fn warn_url_password(name: &str) -> Diagnostic {
    Diagnostic::new(
        "DB-CFG-001",
        Severity::Warning,
        format!(
            "connection `{name}`: the URL contains a password; prefer `password = \"env:NAME\"`"
        ),
    )
}

fn resolve_password(spec: &str) -> Result<String, CoreError> {
    if let Some(var) = spec.strip_prefix("env:") {
        return std::env::var(var)
            .map_err(|_| CoreError::Config(format!("environment variable {var} is not set")));
    }
    if spec.starts_with("keychain:") {
        return Err(CoreError::Config(
            "password source `keychain:` is not yet supported".to_owned(),
        ));
    }
    Err(CoreError::Config(
        "unsupported password source (expected `env:NAME`)".to_owned(),
    ))
}

/// The dialect of a profile: its own, else the one of the URL scheme, else PostgreSQL.
fn profile_dialect(profile: &Profile) -> Dialect {
    profile
        .dialect
        .or_else(|| Dialect::from_url(&profile.url))
        .unwrap_or(Dialect::Postgres)
}

pub fn resolve_profile(name: &str, profile: &Profile) -> Result<Resolved, CoreError> {
    let password = profile
        .password
        .as_deref()
        .map(resolve_password)
        .transpose()?;
    let mut diagnostics = Vec::new();
    if url_password(&profile.url).is_some() {
        diagnostics.push(warn_url_password(name));
    }
    Ok(Resolved {
        name: name.to_owned(),
        dialect: profile_dialect(profile),
        url: profile.url.clone(),
        password,
        diagnostics,
    })
}

pub fn resolve_named(dir: &Path, name: &str) -> Result<Resolved, CoreError> {
    let profiles = load_profiles(dir)?;
    match profiles.get(name) {
        Some(p) => resolve_profile(name, p),
        None => {
            let known: Vec<_> = profiles.keys().map(String::as_str).collect();
            Err(CoreError::Usage(format!(
                "unknown connection `{name}` (known: {})",
                if known.is_empty() {
                    "none".to_owned()
                } else {
                    known.join(", ")
                }
            )))
        }
    }
}

/// `--connection`, else `--url`, else `DATABASE_URL`.
pub fn resolve(
    dir: &Path,
    connection: Option<&str>,
    url: Option<&str>,
) -> Result<Resolved, CoreError> {
    let from_url = |url: String| {
        let mut diagnostics = Vec::new();
        if url_password(&url).is_some() {
            diagnostics.push(warn_url_password("default"));
        }
        Resolved {
            name: "default".to_owned(),
            dialect: Dialect::from_url(&url).unwrap_or(Dialect::Postgres),
            url,
            password: None,
            diagnostics,
        }
    };
    match (connection, url) {
        (Some(_), Some(_)) => Err(CoreError::Usage(
            "use either --connection or --url, not both".to_owned(),
        )),
        (Some(name), None) => resolve_named(dir, name),
        (None, Some(url)) => Ok(from_url(url.to_owned())),
        (None, None) => match std::env::var("DATABASE_URL") {
            Ok(url) if !url.is_empty() => Ok(from_url(url)),
            _ => Err(CoreError::Usage(
                "no connection given; use --connection, --url or set DATABASE_URL".to_owned(),
            )),
        },
    }
}

fn authority_range(url: &str) -> Option<(usize, usize)> {
    let start = url.find("://")? + 3;
    let end = url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |i| start + i);
    Some((start, end))
}

/// The password embedded in the URL (userinfo or `password=` query parameter).
pub fn url_password(url: &str) -> Option<String> {
    if let Some((start, end)) = authority_range(url) {
        let authority = &url[start..end];
        if let Some((userinfo, _)) = authority.rsplit_once('@')
            && let Some((_, pw)) = userinfo.split_once(':')
            && !pw.is_empty()
        {
            return Some(pw.to_owned());
        }
    }
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("password="))
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// The URL with any password replaced by `***`.
pub fn redact_url(url: &str) -> String {
    let mut out = url.to_owned();
    if let Some((start, end)) = authority_range(url) {
        let authority = &url[start..end];
        if let Some((userinfo, host)) = authority.rsplit_once('@')
            && let Some((user, _)) = userinfo.split_once(':')
        {
            out = format!("{}{user}:***@{host}{}", &url[..start], &url[end..]);
        }
    }
    if let Some((base, query)) = out.split_once('?') {
        let query: Vec<String> = query
            .split('&')
            .map(|kv| match kv.strip_prefix("password=") {
                Some(_) => "password=***".to_owned(),
                None => kv.to_owned(),
            })
            .collect();
        out = format!("{base}?{}", query.join("&"));
    }
    out
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileInfo {
    pub name: String,
    pub dialect: Dialect,
    /// URL with any password removed.
    pub url: String,
    /// The password source (`env:NAME`), never the password.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_source: Option<String>,
}

pub fn list(dir: &Path) -> Result<Vec<ProfileInfo>, CoreError> {
    Ok(load_profiles(dir)?
        .into_iter()
        .map(|(name, p)| ProfileInfo {
            name,
            dialect: profile_dialect(&p),
            url: redact_url(&p.url),
            password_source: p.password.as_deref().map(|s| match s.split_once(':') {
                Some((scheme @ ("env" | "keychain"), rest)) => format!("{scheme}:{rest}"),
                _ => "(invalid)".to_owned(),
            }),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_userinfo_and_query_passwords() {
        assert_eq!(
            redact_url("postgres://me:s3cret@db.example:5432/app?sslmode=require"),
            "postgres://me:***@db.example:5432/app?sslmode=require"
        );
        assert_eq!(
            redact_url("postgres://me@localhost/app?password=s3cret&x=1"),
            "postgres://me@localhost/app?password=***&x=1"
        );
        assert_eq!(
            redact_url("postgres://me@localhost/app"),
            "postgres://me@localhost/app"
        );
        assert_eq!(
            url_password("postgres://me:s3cret@h/app").as_deref(),
            Some("s3cret")
        );
        assert_eq!(url_password("postgres://me@h/app"), None);
    }

    #[test]
    fn scrub_removes_passwords_and_urls() {
        let r = Resolved {
            name: "x".into(),
            dialect: Dialect::Postgres,
            url: "postgres://me:s3cret@h/app".into(),
            password: Some("other".into()),
            diagnostics: vec![],
        };
        let out = r.scrub("failed for postgres://me:s3cret@h/app with other");
        assert!(!out.contains("s3cret") && !out.contains("other"), "{out}");
    }

    #[test]
    fn password_sources() {
        assert!(matches!(
            resolve_password("keychain:db"),
            Err(CoreError::Config(m)) if m.contains("not yet supported")
        ));
        let err = resolve_password("hunter2").unwrap_err().to_string();
        assert!(!err.contains("hunter2"));
        assert!(resolve_password("env:DATABEE_SURELY_UNSET_VARIABLE").is_err());
    }
}
