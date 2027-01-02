//! Permissions-Policy for receiver documents and their child frames. Sandboxed srcdoc
//! frames have opaque origins and never inherit the player's CDM connection.
use super::{media_url, HeaderMap, Url};
use sfv::{Dictionary, ListEntry, Parser};
use url::Position;

#[derive(Clone, Default)]
pub(super) struct MediaPolicy {
    sources: Vec<String>,
    implicit: bool,
}

impl MediaPolicy {
    pub fn from_response(headers: &HeaderMap, page: &Url) -> Self {
        let fields: Vec<_> = headers
            .get_all("permissions-policy")
            .iter()
            .map(|value| value.as_bytes())
            .collect();
        let combined = fields.join(&b',');
        let dictionary: Dictionary = Parser::new(&combined).parse().unwrap_or_default();
        let origin = page.origin().ascii_serialization();
        let Some(entry) = dictionary.get("encrypted-media") else {
            return Self {
                sources: vec![origin],
                implicit: true,
            };
        };
        let items = match entry {
            ListEntry::Item(item) => std::slice::from_ref(item),
            ListEntry::InnerList(list) => list.items.as_slice(),
        };
        let mut sources = Vec::new();
        for item in items {
            let value = &item.bare_item;
            let source = match value.as_token().map(|t| t.as_str()) {
                Some("*") => {
                    return Self {
                        sources: vec!["*".into()],
                        implicit: false,
                    }
                }
                Some("self") => origin.clone(),
                None if matches!(entry, ListEntry::InnerList(_)) => {
                    let Some(source) = value.as_string().and_then(|v| expression(v.as_str()))
                    else {
                        continue;
                    };
                    source
                }
                _ => continue,
            };
            sources.push(source);
        }
        let policy = Self {
            sources,
            implicit: false,
        };
        // A feature disabled on this document cannot be delegated.
        if policy.allows(page) {
            policy
        } else {
            Self::default()
        }
    }

    // An absent header permits delegation through the container. An explicit
    // header restricts which origins the container can authorize.
    pub fn delegates(&self, parent: &Url, child: &Url, allow: &str) -> bool {
        if !self.implicit && !self.allows(child) {
            return false;
        }
        let same = parent.origin() == child.origin();
        for directive in allow.split(';') {
            let mut fields = directive.split_ascii_whitespace();
            if fields.next() != Some("encrypted-media") {
                continue;
            }
            let mut fields = fields.peekable();
            return fields.peek().is_none()
                || fields.any(|item| match item {
                    "*" | "'src'" => true,
                    "'self'" => same,
                    _ => expression(item).is_some_and(|source| {
                        Self {
                            sources: vec![source],
                            implicit: false,
                        }
                        .allows(child)
                    }),
                });
        }
        same
    }

    pub fn enabled(&self) -> bool {
        !self.sources.is_empty()
    }

    fn allows(&self, url: &Url) -> bool {
        self.sources.iter().any(|source| {
            if source == "*" {
                return true;
            }
            let Some((scheme, host)) = source.split_once("://") else {
                return source.strip_suffix(':') == Some(url.scheme());
            };
            if scheme != url.scheme() {
                return false;
            }
            let (pattern, target) = match host.strip_suffix(":*") {
                Some(pattern) => (pattern, url.host_str().unwrap_or_default()),
                None => (host, &url[Position::BeforeHost..Position::AfterPort]),
            };
            match pattern.strip_prefix("*.") {
                Some(suffix) => target
                    .strip_suffix(suffix)
                    .is_some_and(|s| s.ends_with('.')),
                None => pattern == target,
            }
        })
    }

    pub fn install(self, ctx: &rquickjs::Ctx<'_>) -> rquickjs::Result<()> {
        ctx.globals().set("__mediaOrigins", self.sources.clone())?;
        ctx.globals().set(
            "__mediaAllows",
            rquickjs::Function::new(ctx.clone(), move |raw: String| {
                media_url(&raw).is_some_and(|url| self.allows(&url))
            })?,
        )
    }
}

fn expression(raw: &str) -> Option<String> {
    if matches!(raw, "https:" | "http:") {
        return Some(raw.into());
    }
    let authority = raw.split_once("://")?.1;
    if authority.is_empty() || authority.contains(['/', '\\', '?', '#', '@']) {
        return None;
    }
    if let Some(base) = raw.strip_suffix(":*") {
        let url = media_url(base)?;
        if !base.to_ascii_lowercase().ends_with(url.host_str()?) {
            return None;
        }
        return Some(format!("{}:*", url.origin().ascii_serialization()));
    }
    Some(media_url(raw)?.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_grants_require_both_container_and_document_permission() {
        let parent = Url::parse("https://cast.example/").unwrap();
        let other = Url::parse("https://media.example/").unwrap();
        let mut headers = HeaderMap::new();
        let policy = MediaPolicy::from_response(&headers, &parent);
        assert!(policy.delegates(&parent, &parent, ""));
        assert!(!policy.delegates(&parent, &parent, "encrypted-media 'none'"));
        assert!(!policy.delegates(&parent, &other, "camera *"));
        assert!(!policy.delegates(&parent, &other, "encrypted-media 'self'"));
        for grant in [
            "encrypted-media",
            "encrypted-media 'src'",
            "camera *; encrypted-media https://media.example",
        ] {
            assert!(policy.delegates(&parent, &other, grant));
        }
        headers.insert(
            "permissions-policy",
            "encrypted-media=(self)".parse().unwrap(),
        );
        let restricted = MediaPolicy::from_response(&headers, &parent);
        assert!(!restricted.delegates(&parent, &other, "encrypted-media *"));
        headers.insert("permissions-policy", "encrypted-media=()".parse().unwrap());
        let disabled = MediaPolicy::from_response(&headers, &parent);
        assert!(!disabled.delegates(&parent, &parent, "encrypted-media"));
    }

    #[test]
    fn encrypted_media_policy_uses_structured_fields_and_origin_boundaries() {
        let page = Url::parse("https://cast.example.org/app").unwrap();
        let mut headers = HeaderMap::new();
        headers.append(
            "permissions-policy",
            "camera=();report-to=errors".parse().unwrap(),
        );
        let directive = r#"encrypted-media=("https://*.example.org" "https://extra.example:444" "https://ports.example:*");report-to=eme"#;
        headers.append("permissions-policy", directive.parse().unwrap());
        let policy = MediaPolicy::from_response(&headers, &page);
        assert!(policy.enabled());
        for (origin, expected) in [
            ("https://cast.example.org:443", true),
            ("https://example.org", false),
            ("https://badexample.org", false),
            ("https://cast.example.org:444", false),
            ("http://cast.example.org", false),
            ("https://extra.example:444", true),
            ("https://ports.example:8443", true),
            ("https://ports.example", true),
            ("https://other.ports.example:8443", false),
        ] {
            assert_eq!(policy.allows(&Url::parse(origin).unwrap()), expected);
        }
        for (value, expected) in [
            ("()", false),
            ("self", true),
            ("(*)", true),
            ("*", true),
            (r#"("https://other.example")"#, false),
            (r#"("https://cast.example.org")"#, true),
            (r#"("self")"#, false),
            (r#"("https:cast.example.org")"#, false),
            (r#"("https://cast.example.org/other")"#, false),
            (r#"("https:")"#, true),
            ("(self)", true),
        ] {
            headers.insert(
                "permissions-policy",
                format!("encrypted-media={value}").parse().unwrap(),
            );
            assert_eq!(
                MediaPolicy::from_response(&headers, &page).enabled(),
                expected,
                "{value}"
            );
        }
    }
}
