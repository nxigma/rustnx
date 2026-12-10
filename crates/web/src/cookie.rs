use http::HeaderValue;
use http::header::SET_COOKIE;

use crate::response::WebResponse;

/// `SameSite` attribute for HTTP cookies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SameSite {
    #[default]
    Strict,
    Lax,
    None,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }
}

/// Attributes for formatting a `Set-Cookie` header.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CookieOptions {
    pub path: String,
    pub domain: Option<String>,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: Option<SameSite>,
    pub max_age_secs: Option<i64>,
}

impl Default for CookieOptions {
    fn default() -> Self {
        Self {
            path: "/".to_string(),
            domain: None,
            http_only: true,
            secure: false,
            same_site: Some(SameSite::Strict),
            max_age_secs: None,
        }
    }
}

/// Returns all values for `name` from a raw `Cookie` request header.
pub fn parse_cookie_values<'a>(header_value: &'a str, name: &str) -> Vec<&'a str> {
    if name.is_empty() {
        return Vec::new();
    }

    header_value
        .split(';')
        .filter_map(|part| {
            let trimmed = part.trim();
            let (cookie_name, cookie_val) = trimmed.split_once('=')?;
            if cookie_name.trim() == name {
                Some(cookie_val.trim())
            } else {
                None
            }
        })
        .collect()
}

/// Formats a `Set-Cookie` header value with the provided attributes.
pub fn format_set_cookie(name: &str, value: &str, options: &CookieOptions) -> String {
    let mut out = format!("{name}={value}");
    if !options.path.is_empty() {
        out.push_str("; Path=");
        out.push_str(&options.path);
    }
    if let Some(domain) = &options.domain
        && !domain.is_empty()
    {
        out.push_str("; Domain=");
        out.push_str(domain);
    }
    if let Some(max_age) = options.max_age_secs {
        out.push_str(&format!("; Max-Age={max_age}"));
    }
    if options.http_only {
        out.push_str("; HttpOnly");
    }
    if let Some(same_site) = options.same_site {
        out.push_str("; SameSite=");
        out.push_str(same_site.as_str());
    }
    if options.secure {
        out.push_str("; Secure");
    }
    out
}

/// Appends a `Set-Cookie` header to `response`, preserving any existing `Set-Cookie` headers.
pub fn append_set_cookie(response: &mut WebResponse, set_cookie_header: &str) {
    if let Ok(value) = HeaderValue::from_str(set_cookie_header) {
        response.headers_mut().append(SET_COOKIE, value);
    }
}
