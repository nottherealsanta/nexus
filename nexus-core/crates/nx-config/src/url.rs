//! `urllib.parse.urlsplit`, as far as validation and permission keys need it.

#[derive(Debug, Default, PartialEq)]
pub struct Parts {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

/// `None` is Python's `ValueError`.
pub fn urlsplit(url: &str) -> Option<Parts> {
    let url: String =
        url.trim_start_matches(|c| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let mut parts = Parts::default();
    let mut rest = url.as_str();
    if let Some((scheme, after)) = rest.split_once(':')
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        parts.scheme = scheme.to_ascii_lowercase();
        rest = after;
    }
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (netloc, tail) = after.split_at(end);
        if netloc.contains('[') != netloc.contains(']') {
            return None;
        }
        if let Some((before, inner)) = netloc.split_once('[') {
            let (host, port) = inner.split_once(']')?;
            let userinfo_ok = before.is_empty() || before.ends_with('@');
            let port_ok = port.is_empty() || port.starts_with(':');
            let address = host.split('%').next().unwrap_or("");
            let host_ok = address.parse::<std::net::Ipv6Addr>().is_ok() || host.starts_with('v');
            if !userinfo_ok || !port_ok || !host_ok {
                return None;
            }
        }
        parts.netloc = netloc.to_string();
        rest = tail;
    }
    let (rest, fragment) = rest.split_once('#').unwrap_or((rest, ""));
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    parts.path = path.to_string();
    parts.query = query.to_string();
    parts.fragment = fragment.to_string();
    Some(parts)
}

impl Parts {
    fn host_port(&self) -> (&str, Option<&str>) {
        let info = self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h);
        if let Some((_, inner)) = info.split_once('[') {
            let (host, after) = inner.split_once(']').unwrap_or((inner, ""));
            (host, after.split_once(':').map(|(_, p)| p))
        } else {
            match info.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (info, None),
            }
        }
    }

    /// Lower-cased host name; empty when there is none.
    pub fn hostname(&self) -> String {
        self.host_port().0.to_lowercase()
    }

    /// `.port`: `Err` for a port that is not a number up to 65535.
    #[allow(clippy::result_unit_err)]
    pub fn port(&self) -> Result<Option<u16>, ()> {
        match self.host_port().1 {
            None | Some("") => Ok(None),
            Some(p) if p.bytes().all(|b| b.is_ascii_digit()) => p.parse().map(Some).map_err(|_| ()),
            Some(_) => Err(()),
        }
    }

    pub fn has_userinfo(&self) -> bool {
        self.netloc.contains('@')
    }
}
