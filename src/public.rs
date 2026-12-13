//! The repository that a sidecar's manifest names as its public one, from
//! Python's `public`.
//!
//! See "Matching `public`" in docs/design.md.

use std::fmt;

use crate::base::text;

/// A repository, as a host and the path below it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoId {
    /// The host, as it was written.
    pub host: String,
    /// The owner and name, with more components for nested groups.
    pub path: Vec<String>,
    /// Whether a remote URL named it over SSH.
    pub ssh: bool,
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        for part in &self.path {
            write!(f, "/{part}")?;
        }
        Ok(())
    }
}

/// Whether each part can be a host or path component: not empty, not `.`
/// or `..`, and without whitespace or a control character below U+0020.
pub fn valid_components<S: AsRef<str>>(parts: &[S]) -> bool {
    parts.iter().map(AsRef::as_ref).all(|p| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && !p.chars().any(|c| text::is_space(c) || c < '\u{20}')
    })
}

/// `host/owner/name`, with more path components allowed for nested groups.
/// A URL, or a leading or trailing `/`, leaves an empty component.
pub fn parse_public(value: &str) -> Option<RepoId> {
    let parts: Vec<&str> = value.split('/').collect();
    if parts.len() < 3 || !valid_components(&parts) || parts[0].contains(':') {
        return None;
    }
    Some(RepoId {
        host: parts[0].to_owned(),
        path: parts[1..].iter().map(|&p| p.to_owned()).collect(),
        ssh: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_repository_is_a_host_and_a_path() {
        let id = parse_public("github.com/example/foo").unwrap();
        assert_eq!(
            id,
            RepoId {
                host: "github.com".into(),
                path: vec!["example".into(), "foo".into()],
                ssh: false,
            }
        );
        assert_eq!(id.to_string(), "github.com/example/foo");
        assert_eq!(
            parse_public("gitlab.com/a/b/c").unwrap().path,
            ["a", "b", "c"]
        );
    }

    #[test]
    fn a_malformed_public_repository_is_none() {
        for value in [
            "",
            "github.com/foo",
            "https://github.com/example/foo",
            "/github.com/example/foo",
            "github.com/example/foo/",
            "github.com//foo",
            "github.com/../foo",
            "github.com/./foo",
            "github.com/ex ample/foo",
            "github.com/ex\u{3000}ample/foo",
            "github.com/ex\u{1}ample/foo",
            "host:22/example/foo",
        ] {
            assert_eq!(parse_public(value), None, "{value:?}");
        }
    }
}
