use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::context::RequestContext;
use crate::middleware::{Middleware, Next, boxed_middleware};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForwardedHeaders(u8);

impl ForwardedHeaders {
    pub const NONE: Self = Self(0);
    pub const X_FORWARDED_FOR: Self = Self(1 << 0);
    pub const X_FORWARDED_PROTO: Self = Self(1 << 1);
    pub const X_FORWARDED_HOST: Self = Self(1 << 2);
    pub const ALL: Self = Self((1 << 0) | (1 << 1) | (1 << 2));

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl Default for ForwardedHeaders {
    fn default() -> Self {
        Self::ALL
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ForwardedHeadersOptions {
    pub forwarded_headers: ForwardedHeaders,
    pub known_proxies: Vec<IpAddr>,
    pub known_networks: Vec<String>,
    pub trust_all: bool,
    pub forward_limit: Option<usize>,
    pub allowed_hosts: Vec<String>,
}

impl Default for ForwardedHeadersOptions {
    fn default() -> Self {
        Self {
            forwarded_headers: ForwardedHeaders::ALL,
            known_proxies: vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ],
            known_networks: Vec::new(),
            trust_all: false,
            forward_limit: Some(1),
            allowed_hosts: Vec::new(),
        }
    }
}

pub fn normalize_ip(raw: &str) -> Option<IpAddr> {
    let trimmed = raw.trim().trim_matches('"');
    let without_brackets = trimmed.strip_prefix('[').and_then(|s| {
        s.split_once(']')
            .map(|(ip, _)| ip)
            .or_else(|| s.strip_suffix(']'))
    });
    let candidate = without_brackets.unwrap_or_else(|| {
        if let Some((ip, port)) = trimmed.rsplit_once(':')
            && ip.contains('.')
            && port.chars().all(|c| c.is_ascii_digit())
        {
            return ip;
        }
        trimmed
    });

    let ip: IpAddr = candidate.parse().ok()?;
    Some(match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    })
}

pub fn is_ip_in_cidr(ip: IpAddr, cidr: &str) -> bool {
    let Some((net_str, prefix_str)) = cidr.trim().split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix_str.parse::<u8>() else {
        return false;
    };
    let Some(network) = normalize_ip(net_str) else {
        return false;
    };
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    };

    match (ip, network) {
        (IpAddr::V4(ip4), IpAddr::V4(net4)) => {
            if prefix > 32 {
                return false;
            }
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - prefix);
            (u32::from(ip4) & mask) == (u32::from(net4) & mask)
        }
        (IpAddr::V6(ip6), IpAddr::V6(net6)) => {
            if prefix > 128 {
                return false;
            }
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - prefix);
            (u128::from(ip6) & mask) == (u128::from(net6) & mask)
        }
        _ => false,
    }
}

pub fn is_proxy_trusted(ip: Option<IpAddr>, options: &ForwardedHeadersOptions) -> bool {
    if options.trust_all {
        return true;
    }
    let Some(ip) = ip else {
        return false;
    };
    let normalized = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        other => other,
    };

    if options.known_proxies.iter().any(|proxy| {
        let p = match proxy {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(*proxy),
            other => *other,
        };
        p == normalized
    }) {
        return true;
    }

    options
        .known_networks
        .iter()
        .any(|cidr| is_ip_in_cidr(normalized, cidr))
}

pub(crate) fn forwarded_headers_middleware(options: ForwardedHeadersOptions) -> Middleware {
    boxed_middleware(move |context: RequestContext, next: Next| {
        let options = options.clone();
        async move {
            let remote_ip = context.client_ip().and_then(|raw| normalize_ip(&raw));

            if is_proxy_trusted(remote_ip, &options) {
                let flags = options.forwarded_headers;
                let forwarded_elements = collect_header_tokens(context.headers(), "forwarded");

                if flags.contains(ForwardedHeaders::X_FORWARDED_FOR) {
                    let xff_entries = collect_header_tokens(context.headers(), "x-forwarded-for");
                    let candidates: Vec<String> = if !xff_entries.is_empty() {
                        xff_entries
                    } else {
                        forwarded_elements
                            .iter()
                            .filter_map(|el| extract_forwarded_param_from_element(el, "for"))
                            .collect()
                    };

                    if !candidates.is_empty() {
                        let mut client_ip: Option<IpAddr> = None;
                        for (hops, candidate_str) in candidates.iter().rev().enumerate() {
                            if let Some(limit) = options.forward_limit
                                && hops >= limit
                            {
                                break;
                            }
                            let Some(candidate) = normalize_ip(candidate_str) else {
                                break;
                            };
                            client_ip = Some(candidate);
                            if !is_proxy_trusted(Some(candidate), &options) {
                                break;
                            }
                        }

                        if let Some(ip) = client_ip {
                            context.set_client_ip(ip.to_string());
                        }
                    }
                }

                if flags.contains(ForwardedHeaders::X_FORWARDED_PROTO) {
                    let proto_entries =
                        collect_header_tokens(context.headers(), "x-forwarded-proto");
                    let rightmost_proto = proto_entries
                        .last()
                        .cloned()
                        .or_else(|| {
                            forwarded_elements
                                .iter()
                                .rev()
                                .find_map(|el| extract_forwarded_param_from_element(el, "proto"))
                        })
                        .map(|p| p.to_ascii_lowercase());

                    if let Some(proto) = rightmost_proto
                        && (proto == "http" || proto == "https")
                    {
                        context.set_scheme(proto);
                    }
                }

                if flags.contains(ForwardedHeaders::X_FORWARDED_HOST) {
                    let host_entries = collect_header_tokens(context.headers(), "x-forwarded-host");
                    let rightmost_host = host_entries.last().cloned().or_else(|| {
                        forwarded_elements
                            .iter()
                            .rev()
                            .find_map(|el| extract_forwarded_param_from_element(el, "host"))
                    });

                    if let Some(host) = rightmost_host
                        && !host.is_empty()
                        && is_host_allowed(&host, &options.allowed_hosts)
                    {
                        context.set_host(host);
                    }
                }
            }

            next.run(context).await
        }
    })
}

fn collect_header_tokens(headers: &http::HeaderMap, name: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for value in headers.get_all(name) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for part in raw.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                tokens.push(trimmed.to_string());
            }
        }
    }
    tokens
}

fn extract_forwarded_param_from_element(element: &str, key: &str) -> Option<String> {
    for part in element.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn strip_port(host: &str) -> &str {
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((addr, _)) = rest.split_once(']') {
            return &host[..addr.len() + 2];
        }
        return host;
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && port.chars().all(|c| c.is_ascii_digit()) => {
            name
        }
        _ => host,
    }
}

fn is_host_allowed(host: &str, allowed_hosts: &[String]) -> bool {
    if allowed_hosts.is_empty() {
        return false;
    }
    let host_without_port = strip_port(host);
    allowed_hosts.iter().any(|allowed| {
        allowed.eq_ignore_ascii_case(host) || allowed.eq_ignore_ascii_case(host_without_port)
    })
}
