//! The connection URL of SQL Server. Pure.
//!
//! `mssql://user:password@host[:port][/database][?options]`; `sqlserver://` is the same.
//! Port 1433 and the login's default database are the defaults. User and password are
//! percent-decoded. Options (names are case-insensitive, `_` and `-` are ignored):
//! `trust_server_certificate=true` accepts any server certificate (a test container has a
//! self-signed one; without it the certificate is verified), `encrypt=off|on|strict`
//! (default `on`).

use databee_adapter::AdapterError;

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: Option<String>,
    pub trust_certificate: bool,
    pub encrypt: Encrypt,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"***")
            .field("database", &self.database)
            .field("trust_certificate", &self.trust_certificate)
            .field("encrypt", &self.encrypt)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encrypt {
    Off,
    On,
    Strict,
}

fn decode(text: &str) -> Result<String, AdapterError> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = text
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| AdapterError::Connection("bad percent escape in the URL".into()))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| AdapterError::Connection("the URL is not UTF-8".into()))
}

fn norm(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Reads `url`; `password`, if given, replaces the one in the URL.
pub fn parse_url(url: &str, password: Option<&str>) -> Result<Target, AdapterError> {
    let bad = |m: &str| AdapterError::Connection(format!("invalid SQL Server URL: {m}"));
    let rest = ["mssql://", "sqlserver://"]
        .iter()
        .find_map(|p| {
            url.get(..p.len())
                .filter(|s| s.eq_ignore_ascii_case(p))
                .map(|_| &url[p.len()..])
        })
        .ok_or_else(|| bad("the scheme must be mssql:// or sqlserver://"))?;
    let (rest, query) = match rest.split_once('?') {
        Some((r, q)) => (r, Some(q)),
        None => (rest, None),
    };
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (rest, None),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (user, url_password) = match userinfo {
        Some(u) => match u.split_once(':') {
            Some((n, p)) => (decode(n)?, decode(p)?),
            None => (decode(u)?, String::new()),
        },
        None => (String::new(), String::new()),
    };
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        let (h, after) = inner.split_once(']').ok_or_else(|| bad("unclosed `[`"))?;
        (h.to_owned(), after.strip_prefix(':'))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (hostport.to_owned(), None),
        }
    };
    if host.is_empty() {
        return Err(bad("no host"));
    }
    let port = match port {
        Some(p) if !p.is_empty() => p.parse::<u16>().map_err(|_| bad("bad port"))?,
        _ => 1433,
    };
    let database = path.map(decode).transpose()?.filter(|d| !d.is_empty());
    let mut target = Target {
        host,
        port,
        user,
        password: password.map(str::to_owned).unwrap_or(url_password),
        database,
        trust_certificate: false,
        encrypt: Encrypt::On,
    };
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = decode(v)?;
        match norm(k).as_str() {
            "trustservercertificate" => {
                target.trust_certificate =
                    matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes")
            }
            "encrypt" => {
                target.encrypt = match v.to_ascii_lowercase().as_str() {
                    "off" | "false" | "no" => Encrypt::Off,
                    "on" | "true" | "yes" => Encrypt::On,
                    "strict" => Encrypt::Strict,
                    _ => return Err(bad("encrypt must be off, on or strict")),
                }
            }
            _ => return Err(bad(&format!("unknown option `{k}`"))),
        }
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_url_is_read() {
        let t = parse_url(
            "mssql://sa:p%40ss%3Aw@db.example:14330/shop?trust_server_certificate=true&encrypt=strict",
            None,
        )
        .unwrap();
        assert_eq!(t.host, "db.example");
        assert_eq!(t.port, 14330);
        assert_eq!(t.user, "sa");
        assert_eq!(t.password, "p@ss:w");
        assert_eq!(t.database.as_deref(), Some("shop"));
        assert!(t.trust_certificate);
        assert_eq!(t.encrypt, Encrypt::Strict);
        assert!(!format!("{t:?}").contains("p@ss"));
    }

    #[test]
    fn defaults_and_the_separate_password() {
        let t = parse_url("sqlserver://sa@[::1]", Some("secret")).unwrap();
        assert_eq!((t.host.as_str(), t.port), ("::1", 1433));
        assert_eq!(t.password, "secret");
        assert_eq!(t.database, None);
        assert!(!t.trust_certificate);
        assert_eq!(t.encrypt, Encrypt::On);
    }

    #[test]
    fn bad_urls_are_refused() {
        for url in [
            "postgres://u@h/db",
            "mssql://u@/db",
            "mssql://u@h:x/db",
            "mssql://u@h/db?nope=1",
            "mssql://u@h/db?encrypt=maybe",
            "mssql://u:%zz@h/db",
        ] {
            assert!(parse_url(url, None).is_err(), "{url}");
        }
    }
}
