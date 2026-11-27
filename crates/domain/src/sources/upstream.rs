//! Upstream sources: Resources that came from somewhere other than the user's disk, pinned.
//!
//! An *upstream source* is what the user added: a repository path, a marketplace plugin, or a
//! Kitling catalog entry. It owns a *pin* (`{ commit, upstream_digest }`) and its member
//! Resources, and is reviewed and updated as a unit. The baseline of every member is the upstream
//! bundle at the pin, kept as a source capsule; "locally modified" is derived from the three-way
//! plan ([`is_locally_modified`]), never stored.
//!
//! Every value here is validated before anything is stored or `git` runs: URLs, references, and
//! paths that a hostile caller could turn into options, other transports, or pathspec magic are
//! refused. Nothing here reads a network or a filesystem.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::bundle_digest::bundle_digest_v1;
use crate::digest::sha256_hex;
use crate::errors::ValidationError;
use crate::identifiers::{BundleDigest, CanonicalRelativePath, ResourceId};
use crate::resource::ResourceFile;
use crate::three_way::{ThreeWayClassification, ThreeWayPlan};

/// Most members one upstream source may hold.
pub const MAX_UPSTREAM_MEMBERS: usize = 200;
/// Longest source URL accepted, in bytes.
const MAX_URL_BYTES: usize = 2_048;
/// Longest branch or tag name accepted, in bytes.
const MAX_REFERENCE_BYTES: usize = 255;
/// Longest plugin name or catalog entry id accepted, in bytes.
const MAX_NAME_BYTES: usize = 128;

fn refused(message: impl Into<String>, field: &str) -> ValidationError {
    ValidationError::new(message, field)
}

macro_rules! string_value {
    ($name:ident) => {
        impl $name {
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ValidationError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::parse(&value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

/// How a URL reaches its host; validation rules differ by transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UrlTransport {
    /// `https://host/path`.
    Https,
    /// `ssh://[user@]host[:port]/path`.
    Ssh,
    /// scp-like `user@host:path`.
    Scp,
}

/// A git repository URL that passed validation.
///
/// It is `https://`, `ssh://`, or scp-like `user@host:path`, all ASCII, with no credentials, no
/// query or fragment, and no host or path segment that `git` or `ssh` could read as an option.
///
/// The URL is the source's identity; names in catalogs and frontmatter are display text.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct SourceUrl {
    value: String,
    /// Where each part lies in `value`, split once when it was validated.
    spans: UrlSpans,
}

/// Byte ranges of a validated URL's parts in its text (a URL is at most [`MAX_URL_BYTES`], so
/// `u16` holds every offset).
#[derive(Clone, Copy, Debug)]
struct UrlSpans {
    transport: Option<UrlTransport>,
    user: Option<(u16, u16)>,
    host: (u16, u16),
    port: Option<(u16, u16)>,
    path: (u16, u16),
}

impl UrlSpans {
    /// The spans of `parts`, which were split from `value`.
    fn of(value: &str, parts: &UrlParts<'_>) -> Self {
        let span = |part: &str| {
            let start = (part.as_ptr() as usize).saturating_sub(value.as_ptr() as usize);
            let offset = |at: usize| u16::try_from(at).unwrap_or(u16::MAX);
            (offset(start), offset(start + part.len()))
        };
        Self {
            transport: parts.transport,
            user: parts.user.map(span),
            host: span(parts.host),
            port: parts.port.map(span),
            path: span(parts.path),
        }
    }
}

// The spans are derived from the text, so the text alone decides equality and order.
impl PartialEq for SourceUrl {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl Eq for SourceUrl {}

impl std::hash::Hash for SourceUrl {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.value.hash(state);
    }
}

impl PartialOrd for SourceUrl {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SourceUrl {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.value.cmp(&other.value)
    }
}

impl TryFrom<String> for SourceUrl {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let spans = split_url(&value)
            .map(|parts| UrlSpans::of(&value, &parts))
            .map_err(|message| refused(message, "url"))?;
        Ok(Self { value, spans })
    }
}

impl From<SourceUrl> for String {
    fn from(url: SourceUrl) -> Self {
        url.value
    }
}

impl fmt::Display for SourceUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.value)
    }
}

/// The parts of a validated URL.
struct UrlParts<'a> {
    transport: Option<UrlTransport>,
    user: Option<&'a str>,
    host: &'a str,
    port: Option<&'a str>,
    path: &'a str,
}

impl SourceUrl {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Validates a repository URL.
    ///
    /// # Errors
    ///
    /// Refuses another transport (`file://`, `ext::`, `fd::`, `git://`, `http://`, …), a URL with
    /// a password or token, a query or fragment, a host or path segment beginning with `-`, a
    /// non-ASCII host, and any control character or space.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        Self::try_from(value.to_owned())
    }

    /// What the source is shown as: host and owner/repository, never a self-declared name.
    ///
    /// The one normalisation of a repository: the host lower-cased (hosts are
    /// case-insensitive), and a trailing `/` and `.git` trimmed. Two URLs with one identity are
    /// one repository.
    #[must_use]
    pub fn identity(&self) -> String {
        format!("{}/{}", self.host().to_ascii_lowercase(), self.short_name())
    }

    /// The repository's web page for Show source: always `https://`, built from the validated
    /// host and owner/repository alone (no user, port, or `.git`), never the stored string.
    #[must_use]
    pub fn web_page(&self) -> String {
        format!("https://{}", self.identity())
    }

    /// The host as written (hosts are case-insensitive: lower-case it to compare).
    #[must_use]
    pub fn host(&self) -> &str {
        self.parts().host
    }

    /// Whether git reaches this URL over ssh (`ssh://` or scp-like `user@host:path`), where a
    /// server's text is not marked as remote in git's output.
    #[must_use]
    pub fn uses_ssh(&self) -> bool {
        !self.value.starts_with("https://")
    }

    /// Whether the host is a private or shared address literal: 10/8, 172.16/12, 192.168/16, or
    /// the carrier-grade NAT range 100.64/10. Loopback and link-local literals never parse. A
    /// preview from anything but the app refuses these, so a caller cannot point Kitling at the
    /// user's own network (a DNS name is not resolved here).
    #[must_use]
    pub fn is_private_address(&self) -> bool {
        self.host()
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| {
                let [first, second, ..] = address.octets();
                address.is_private() || (first == 100 && (64..128).contains(&second))
            })
    }

    /// The owner: the first segment of the repository path (`acme` of `acme/tool`).
    #[must_use]
    pub fn owner(&self) -> &str {
        let path = self.parts().path.trim_matches('/');
        path.split('/').next().unwrap_or_default()
    }

    /// The namespace: every segment of the repository path but the last (`acme` of
    /// `acme/tool`, `group/sub` of `group/sub/repo`, `v3/org/project` of Azure DevOps'
    /// `v3/org/project/repo`). Empty for a one-segment path.
    fn namespace(&self) -> &str {
        let path = self.parts().path.trim_matches('/');
        path.rsplit_once('/').map_or("", |(namespace, _)| namespace)
    }

    /// The port as written, if any.
    fn port(&self) -> Option<&str> {
        self.parts().port
    }

    /// Whether `other` is reached the same way (the same transport form, ssh user, host, and
    /// port) and under the same namespace: a repository a marketplace catalog names is fetched
    /// with the user's credentials only then (sources plan, Decisions → Access).
    ///
    /// The scp form (`git@h:acme/x`) is relative to the ssh user's home folder while
    /// `ssh://git@h/acme/x` is absolute, so the two can name different directories; they, an
    /// `https://` form, and another ssh user never match, and the fetch is anonymous.
    ///
    /// The namespace is the whole path but the repository, so `v3/evilorg/x` never matches
    /// `v3/victimcorp/p/secret` and `group/sub/a` never matches `group/b`. Host and namespace
    /// compare ASCII case-insensitively, as hosts and the common git hosts' owners do; a
    /// different (or a missing against a written) port is another server.
    #[must_use]
    pub fn shares_host_and_owner(&self, other: &Self) -> bool {
        let namespace = self.namespace();
        let (mine, theirs) = (self.parts(), other.parts());
        !namespace.is_empty()
            && mine.transport == theirs.transport
            && mine.user == theirs.user
            && self.host().eq_ignore_ascii_case(other.host())
            && self.port() == other.port()
            && namespace.eq_ignore_ascii_case(other.namespace())
    }

    /// Whether `other` is this repository reached the same way: the same
    /// [`Self::identity`], transport, user, and port. Two spellings that only differ in the
    /// host's case or a trailing `/` or `.git` are; another port, user, or transport is not.
    #[must_use]
    pub fn is_same_repository(&self, other: &Self) -> bool {
        let (mine, theirs) = (self.parts(), other.parts());
        self.identity() == other.identity()
            && mine.transport == theirs.transport
            && mine.user == theirs.user
            && mine.port == theirs.port
    }

    /// The short form for status lines and lists: owner/repository, without the host.
    #[must_use]
    pub fn short_name(&self) -> String {
        let path = self.parts().path.trim_matches('/');
        path.strip_suffix(".git").unwrap_or(path).to_owned()
    }

    fn parts(&self) -> UrlParts<'_> {
        let text = |(start, end): (u16, u16)| {
            self.value
                .get(usize::from(start)..usize::from(end))
                .unwrap_or_default()
        };
        UrlParts {
            transport: self.spans.transport,
            user: self.spans.user.map(text),
            host: text(self.spans.host),
            port: self.spans.port.map(text),
            path: text(self.spans.path),
        }
    }
}

#[allow(clippy::too_many_lines)] // One pass over the URL grammar reads best in one function.
fn split_url(value: &str) -> Result<UrlParts<'_>, &'static str> {
    if value.is_empty() || value.len() > MAX_URL_BYTES {
        return Err("A source URL must be between 1 and 2048 bytes");
    }
    if value
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err("A source URL may not hold control characters or spaces");
    }
    if !value.is_ascii() {
        return Err("A source URL must be ASCII (use the punycode form of its host)");
    }
    if value.contains('\\') {
        return Err("A source URL may not hold a backslash");
    }
    if has_encoded_control(value) {
        return Err("A source URL may not hold an encoded control character");
    }
    if value.contains('?') {
        return Err("A source URL may not have a query");
    }
    if value.contains('#') {
        return Err("A source URL may not have a fragment");
    }
    let (transport, authority, path) = if let Some(rest) = value.strip_prefix("https://") {
        let (authority, path) = rest.split_once('/').ok_or("A source URL needs a path")?;
        (UrlTransport::Https, authority, path)
    } else if let Some(rest) = value.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/').ok_or("A source URL needs a path")?;
        (UrlTransport::Ssh, authority, path)
    } else if value.contains("://") || value.contains("::") {
        return Err("Only https://, ssh://, and user@host:path sources are allowed");
    } else {
        // scp-like `user@host:path`: the user is required, so `ext::…` and a bare `host:path`
        // (which git may read as a local path) never match.
        let (authority, path) = value
            .split_once(':')
            .ok_or("Only https://, ssh://, and user@host:path sources are allowed")?;
        if !authority.contains('@') || authority.contains('/') {
            return Err("Only https://, ssh://, and user@host:path sources are allowed");
        }
        (UrlTransport::Scp, authority, path)
    };
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((user, host_port)) => (Some(user), host_port),
        None => (None, authority),
    };
    if let Some(user) = user {
        if transport == UrlTransport::Https {
            return Err("A source URL may not carry credentials");
        }
        if user.contains(':') {
            return Err("A source URL may not carry a password");
        }
        if user.is_empty()
            || user.starts_with('-')
            || !user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err("A source URL has an unsafe user name");
        }
    }
    let (host, port) = match (transport, host_port.rsplit_once(':')) {
        (UrlTransport::Https | UrlTransport::Ssh, Some((host, port))) => {
            if port.is_empty()
                || port.len() > 5
                || !port.bytes().all(|byte| byte.is_ascii_digit())
                || !port
                    .parse::<u32>()
                    .is_ok_and(|port| (1..=65_535).contains(&port))
            {
                return Err("A source URL has an invalid port");
            }
            (host, Some(port))
        }
        (UrlTransport::Scp, Some(_)) => return Err("A source URL has an invalid host"),
        (_, None) => (host_port, None),
    };
    if host.is_empty() {
        return Err("A source URL needs a host");
    }
    if host.starts_with('-') {
        return Err("A source host may not begin with '-'");
    }
    if host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return Err("A source URL has an invalid host");
    }
    if is_local_or_numeric_host(host) {
        return Err(
            "A source host may not be this computer, a link-local address, or an \
                    unusual numeric address",
        );
    }
    let relative = path.strip_prefix('/').unwrap_or(path);
    let relative = relative.strip_suffix('/').unwrap_or(relative);
    if relative.is_empty() {
        return Err("A source URL needs a repository path");
    }
    for segment in relative.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err("A source URL has an invalid path");
        }
        // `git` never sees a decoded URL from Kitling, but a remote helper or ssh may decode
        // one, so a percent-encoded `-` (`%2d`) is refused like a literal one.
        if segment.starts_with('-')
            || segment
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("%2d"))
        {
            return Err("A source path segment may not begin with '-'");
        }
        // A remote helper or server may decode `%2e` into `.` or `%2f` into `/`, turning a
        // plain segment into `..` or two segments, so neither is allowed in any case.
        if segment.as_bytes().windows(3).any(|window| {
            window[0] == b'%' && window[1] == b'2' && matches!(window[2], b'e' | b'E' | b'f' | b'F')
        }) {
            return Err("A source path may not hold an encoded '.' or '/'");
        }
        check_decoded_segment(segment)?;
    }
    Ok(UrlParts {
        transport: Some(transport),
        user,
        host,
        port,
        path,
    })
}

/// Checks a path segment percent-decoded once, as a remote helper or server may decode it.
/// Validation only: the URL handed to git stays as written.
///
/// Refuses a decoded `/`, `\`, or `;`, an encoded `%` (a double-encoded segment), a decoded
/// segment of `.` or `..`, and a decoded leading `-`. `%20` stays allowed (Azure DevOps project
/// names hold it); a `%` not followed by two hex digits is not an escape and stays as written.
fn check_decoded_segment(segment: &str) -> Result<(), &'static str> {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escape = (bytes[index] == b'%')
            .then(|| bytes.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escape {
            if byte == b'%' {
                return Err("A source path may not hold an encoded '%'");
            }
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    if decoded
        .iter()
        .any(|byte| matches!(byte, b'/' | b'\\' | b';'))
    {
        return Err("A source path segment may not hold '/', '\\', or ';', even encoded");
    }
    if decoded == b"." || decoded == b".." {
        return Err("A source URL has an invalid path");
    }
    if decoded.first() == Some(&b'-') {
        return Err("A source path segment may not begin with '-'");
    }
    Ok(())
}

/// Whether `value` holds a percent-encoded control character (`%00`–`%1f`, `%7f`), which a
/// remote helper or ssh may decode into a newline, NUL, or escape.
fn has_encoded_control(value: &str) -> bool {
    value.as_bytes().windows(3).any(|window| {
        window[0] == b'%'
            && std::str::from_utf8(&window[1..])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .is_some_and(|byte| byte < 0x20 || byte == 0x7f)
    })
}

/// Whether a host names this computer (`localhost`, `*.localhost`, 127/8, 0/8) or a link-local
/// address (169.254/16), or is a numeric form other than a plain dotted quad. The resolver reads
/// `127.1`, `2130706433`, and `0x7f.0.0.1` as IPv4 addresses, so any numeric host that is not
/// four plain decimal octets is refused rather than interpreted. A DNS name that resolves to a
/// local address is not caught here (the name is never resolved before `git` runs).
fn is_local_or_numeric_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let last = host.rsplit('.').next().unwrap_or_default();
    let numeric = last.bytes().all(|byte| byte.is_ascii_digit()) || last.starts_with("0x");
    if !numeric {
        return false;
    }
    host.parse::<std::net::Ipv4Addr>().map_or(true, |address| {
        address.is_loopback() || address.is_link_local() || address.octets()[0] == 0
    })
}

/// A full commit id: 40 (SHA-1) or 64 (SHA-256) lowercase hex characters.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct CommitId(String);

string_value!(CommitId);

impl CommitId {
    /// Validates a full commit id.
    ///
    /// # Errors
    ///
    /// Refuses anything but 40 or 64 lowercase hex characters.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        if is_full_commit(value) {
            Ok(Self(value.to_owned()))
        } else {
            Err(refused(
                "A commit must be 40 or 64 lowercase hex characters",
                "commit",
            ))
        }
    }
}

fn is_full_commit(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// What a source follows: a branch or tag that passes `git check-ref-format` rules, or a full
/// commit. Short commit ids are refused: they are ambiguous and could name a branch.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct GitReference(String);

string_value!(GitReference);

impl GitReference {
    /// Validates a branch, tag, or full commit.
    ///
    /// # Errors
    ///
    /// Refuses a leading `-`, `:`, `+`, `*`, `^`, or `~`, any `..` or `@{`, a short commit id
    /// (7 or more hex characters with a letter), and everything
    /// `git check-ref-format --allow-onelevel` refuses. An all-digit name passes as a branch or
    /// tag, so Phase 5 must fetch named references fully qualified (`refs/heads/…` or
    /// `refs/tags/…`), never as a bare name git could read as an abbreviated commit.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        check_reference(value).map_err(|message| refused(message, "reference"))?;
        Ok(Self(value.to_owned()))
    }

    /// The full commit this reference names, when it is one.
    #[must_use]
    pub fn commit(&self) -> Option<CommitId> {
        is_full_commit(&self.0).then(|| CommitId(self.0.clone()))
    }
}

fn check_reference(value: &str) -> Result<(), &'static str> {
    if value.is_empty() || value.len() > MAX_REFERENCE_BYTES {
        return Err("A reference must be between 1 and 255 bytes");
    }
    if value.starts_with(['-', ':', '+', '*', '^', '~']) {
        return Err("A reference may not begin with -, :, +, *, ^, or ~");
    }
    if !value.is_ascii() {
        return Err("A reference must be ASCII");
    }
    // Hex of full commit length must be a full lowercase commit. Shorter hex with a letter is
    // a short commit id; all digits (`20251017`) and short names (`cafe`) are branches or tags.
    if value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        if matches!(value.len(), 40 | 64) && !is_full_commit(value) {
            return Err("A commit must be the full 40 or 64 lowercase hex characters");
        }
        if (7..64).contains(&value.len())
            && value.len() != 40
            && value.bytes().any(|byte| byte.is_ascii_alphabetic())
        {
            return Err("A commit must be the full 40 or 64 lowercase hex characters");
        }
    }
    if value
        .chars()
        .any(|character| character.is_control() || character == ' ')
        || value.contains(['~', '^', ':', '?', '*', '[', '\\'])
    {
        return Err("A reference holds a character git does not allow");
    }
    if value.contains("..") || value.contains("@{") || value == "@" {
        return Err("A reference may not hold .. or @{");
    }
    if value.starts_with('/') || value.ends_with('/') || value.contains("//") {
        return Err("A reference has an empty component");
    }
    if value.ends_with('.') {
        return Err("A reference may not end with '.'");
    }
    if value.split('/').any(|component| {
        component.starts_with('.') || component.to_ascii_lowercase().ends_with(".lock")
    }) {
        return Err("A reference component may not begin with '.' or end with .lock");
    }
    Ok(())
}

/// A path inside an upstream repository: a canonical relative path that is not pathspec magic
/// (it may not begin with `:`) and holds no control characters.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct UpstreamPath(String);

string_value!(UpstreamPath);

impl UpstreamPath {
    /// Validates a repository path.
    ///
    /// # Errors
    ///
    /// Refuses an empty, absolute, or traversing path, one beginning with `:`, and any control
    /// character.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        CanonicalRelativePath::try_new(value).map_err(|_| refused("A path is unsafe", "path"))?;
        if value.starts_with(':') {
            return Err(refused("A path may not begin with ':'", "path"));
        }
        if value.chars().any(char::is_control) {
            return Err(refused("A path may not hold control characters", "path"));
        }
        Ok(Self(value.to_owned()))
    }

    /// Whether `other` is this path or lies inside it.
    #[must_use]
    pub fn contains(&self, other: &Self) -> bool {
        other.0 == self.0
            || other
                .0
                .strip_prefix(&self.0)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// A marketplace plugin name or a Kitling catalog entry id: an identifier, never display text.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct UpstreamName(String);

string_value!(UpstreamName);

impl UpstreamName {
    /// Validates a plugin name or catalog entry id.
    ///
    /// # Errors
    ///
    /// Refuses an empty or long value, a leading `-`, and anything but ASCII letters, digits,
    /// and `-_.:@/`.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        if value.is_empty()
            || value.len() > MAX_NAME_BYTES
            || value.starts_with('-')
            || !value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(byte, b'-' | b'_' | b'.' | b':' | b'@' | b'/')
            })
        {
            return Err(refused("A plugin or catalog entry name is unsafe", "name"));
        }
        Ok(Self(value.to_owned()))
    }
}

/// The member fields of a marketplace catalog entry that defines its plugin (`strict: false`).
///
/// A JSON object of at most [`MAX_DEFINITION_BYTES`] holding only `skills`, `agents`, and
/// `commands`, each a path, a list of paths, or (for `commands`) a map of commands to
/// `{ "source": path }`. The plugin reader checks each path.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct PluginDefinition(String);

string_value!(PluginDefinition);

/// Longest plugin definition accepted, in bytes.
pub const MAX_DEFINITION_BYTES: usize = 4_096;

/// The member fields a plugin definition may hold.
pub const DEFINITION_FIELDS: [&str; 3] = ["skills", "agents", "commands"];

impl PluginDefinition {
    /// Validates a plugin definition.
    ///
    /// # Errors
    ///
    /// Refuses an empty or long value, anything but a JSON object, a field other than the
    /// member fields, and a field that is not a path or a list of paths (or, for `commands`,
    /// a map of commands to objects whose `source`, if any, is a path).
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        let invalid = || refused("A plugin definition is invalid", "definition");
        if value.is_empty() || value.len() > MAX_DEFINITION_BYTES {
            return Err(refused(
                format!("A plugin definition holds between 1 and {MAX_DEFINITION_BYTES} bytes"),
                "definition",
            ));
        }
        let parsed: serde_json::Value = serde_json::from_str(value).map_err(|_| invalid())?;
        let fields = parsed.as_object().ok_or_else(invalid)?;
        let is_paths = |value: &serde_json::Value| match value {
            serde_json::Value::String(_) => true,
            serde_json::Value::Array(items) => items.iter().all(serde_json::Value::is_string),
            _ => false,
        };
        for (name, field) in fields {
            let valid = match (name.as_str(), field) {
                ("commands", serde_json::Value::Object(commands)) => {
                    commands.values().all(|command| {
                        command.as_object().is_some_and(|command| {
                            command
                                .iter()
                                .all(|(key, source)| key == "source" && source.is_string())
                        })
                    })
                }
                (name, field) => DEFINITION_FIELDS.contains(&name) && is_paths(field),
            };
            if !valid {
                return Err(invalid());
            }
        }
        Ok(Self(value.to_owned()))
    }
}

/// What the user added. Portable: it may sync and export.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum UpstreamSourceKind {
    /// A path in a git repository, following a branch, tag, or commit (the default branch when
    /// none is given).
    Git {
        url: SourceUrl,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<UpstreamPath>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<GitReference>,
    },
    /// One plugin of a Claude Code or Codex marketplace catalog. `catalog` is the marketplace
    /// repository (its path is the marketplace root); `location` is where the plugin's files
    /// were read: a folder of the catalog repository, or another repository the catalog names.
    /// The plugin is shown by its location, never by a name the catalog gives it.
    ///
    /// `definition` holds the member fields (`skills`, `agents`, `commands`) of a catalog entry
    /// that defines its plugin itself (`strict: false`), as the JSON object the plugin reader
    /// overlays on the plugin's own manifest; `None` when the plugin's files define it.
    Marketplace {
        catalog: ProposedSource,
        plugin: UpstreamName,
        location: ProposedSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        definition: Option<PluginDefinition>,
    },
    /// One entry of the signed Kitling catalog.
    KitlingCatalog { entry: UpstreamName },
}

impl UpstreamSourceKind {
    /// The stored kind name: `git`, `marketplace`, or `kitling-catalog`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Git { .. } => "git",
            Self::Marketplace { .. } => "marketplace",
            Self::KitlingCatalog { .. } => "kitling-catalog",
        }
    }

    /// What the source is shown as: host and owner/repository for a URL, never a self-declared
    /// name.
    #[must_use]
    pub fn identity(&self) -> String {
        match self {
            Self::Git { url, path, .. } => path.as_ref().map_or_else(
                || url.identity(),
                |path| format!("{}/{}", url.identity(), path),
            ),
            Self::Marketplace { location, .. } => location.kind().identity(),
            Self::KitlingCatalog { entry } => format!("Kitling catalog · {entry}"),
        }
    }

    /// The key two kinds share exactly when they are one source: the kind, the repository's
    /// [`SourceUrl::identity`], and the folder, reference, plugin, or entry exactly. A Library
    /// holds at most one source per key.
    #[must_use]
    pub fn source_key(&self) -> String {
        match self {
            Self::Git {
                url,
                path,
                reference,
            } => format!(
                "git\0{}\0{}\0{}",
                url.identity(),
                path.as_ref().map_or("", UpstreamPath::as_str),
                reference.as_ref().map_or("", GitReference::as_str)
            ),
            Self::Marketplace {
                catalog, plugin, ..
            } => format!(
                "marketplace\0{}\0{}\0{}\0{plugin}",
                catalog.url.identity(),
                catalog.path.as_ref().map_or("", UpstreamPath::as_str),
                catalog.reference.as_ref().map_or("", GitReference::as_str)
            ),
            Self::KitlingCatalog { entry } => format!("kitling-catalog\0{entry}"),
        }
    }

    /// Whether `self` is another folder of `other`'s git repository at the same reference
    /// (Change source folder): two git sources with the same URL and reference and a different
    /// path.
    #[must_use]
    pub fn is_folder_of(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Git {
                    url,
                    path,
                    reference,
                },
                Self::Git {
                    url: other_url,
                    path: other_path,
                    reference: other_reference,
                },
            ) => url == other_url && reference == other_reference && path != other_path,
            _ => false,
        }
    }

    /// Whether `self` is the plugin `other` moved within its own repository: the same plugin of
    /// the same catalog, read from another folder, reference, or commit (or another definition)
    /// of the same repository reached the same way ([`SourceUrl::is_same_repository`]). A move
    /// to another repository, host, port, user, or transport is never this: it needs a new
    /// install, with its own review.
    #[must_use]
    pub fn is_plugin_moved_within_repository(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Marketplace {
                    catalog,
                    plugin,
                    location,
                    ..
                },
                Self::Marketplace {
                    catalog: other_catalog,
                    plugin: other_plugin,
                    location: other_location,
                    ..
                },
            ) => {
                catalog == other_catalog
                    && plugin == other_plugin
                    && location.url.is_same_repository(&other_location.url)
                    && self != other
            }
            _ => false,
        }
    }

    /// Whether a source stored as `other` may be re-pointed at `self` by an ordinary update
    /// review: another folder of the same git repository, or a plugin its catalog moved within
    /// the plugin's own repository.
    #[must_use]
    pub fn is_relocation_of(&self, other: &Self) -> bool {
        self.is_folder_of(other) || self.is_plugin_moved_within_repository(other)
    }

    /// Whether `self` and `other` are one source: the same [`Self::source_key`], or two plugins
    /// read from the same repository and folder (through two catalogs, or one catalog at another
    /// reference or path), whatever reference each is read at.
    #[must_use]
    pub fn is_same_source(&self, other: &Self) -> bool {
        let location = |kind: &Self| match kind {
            Self::Marketplace { location, .. } => Some((
                location.url.identity(),
                location.path.as_ref().map(ToString::to_string),
            )),
            _ => None,
        };
        self.source_key() == other.source_key()
            || location(self).is_some_and(|key| location(other) == Some(key))
    }

    /// The owner of the repository the source's files come from (`acme` of
    /// `github.com/acme/tools`, or of the Kitling catalog entry `acme/pdf`), for the name a
    /// renamed member takes.
    #[must_use]
    pub fn owner(&self) -> &str {
        match self {
            Self::Git { url, .. } => url.owner(),
            Self::Marketplace { location, .. } => location.url.owner(),
            Self::KitlingCatalog { entry } => entry.as_str().split('/').next().unwrap_or_default(),
        }
    }

    /// This git source moved to `path` (Change source folder); `None` for another kind.
    #[must_use]
    pub fn with_path(&self, path: Option<UpstreamPath>) -> Option<Self> {
        match self {
            Self::Git { url, reference, .. } => Some(Self::Git {
                url: url.clone(),
                path,
                reference: reference.clone(),
            }),
            _ => None,
        }
    }

    /// What to fetch for a git source; `None` for another kind.
    #[must_use]
    pub fn proposed(&self) -> Option<ProposedSource> {
        match self {
            Self::Git {
                url,
                path,
                reference,
            } => Some(ProposedSource {
                url: url.clone(),
                reference: reference.clone(),
                path: path.clone(),
            }),
            _ => None,
        }
    }

    /// The short form for status lines and lists: owner/repository for a URL.
    #[must_use]
    pub fn short_name(&self) -> String {
        match self {
            Self::Git { url, .. } => url.short_name(),
            Self::Marketplace { location, .. } => location.url.short_name(),
            Self::KitlingCatalog { entry } => entry.to_string(),
        }
    }
}

/// Where a source is pinned: the commit locates the bytes, and `upstream_digest` (the bundle
/// digest of every upstream file under the source path) identifies them.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpstreamPin {
    pub commit: CommitId,
    pub upstream_digest: BundleDigest,
}

/// One member Resource of a source and the folder it comes from, relative to the source path
/// (`None` for the source path itself).
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpstreamMember {
    pub resource_id: ResourceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_path: Option<UpstreamPath>,
}

/// An upstream source with its pin and members.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamSource {
    pub id: crate::identifiers::UpstreamSourceId,
    #[serde(flatten)]
    pub kind: UpstreamSourceKind,
    pub pin: UpstreamPin,
    pub members: Vec<UpstreamMember>,
}

/// Checks the members of a source: at least one, at most [`MAX_UPSTREAM_MEMBERS`], each
/// Resource and folder at most once, and no member folder inside another.
///
/// # Errors
///
/// Returns the first violation.
pub fn validate_members(members: &[UpstreamMember]) -> Result<(), ValidationError> {
    if members.is_empty() || members.len() > MAX_UPSTREAM_MEMBERS {
        return Err(refused(
            format!("An upstream source holds between 1 and {MAX_UPSTREAM_MEMBERS} members"),
            "members",
        ));
    }
    for (index, member) in members.iter().enumerate() {
        for other in &members[index + 1..] {
            if member.resource_id == other.resource_id {
                return Err(refused("A Resource is a member twice", "members"));
            }
            let overlaps = match (&member.upstream_path, &other.upstream_path) {
                (Some(left), Some(right)) => left.contains(right) || right.contains(left),
                _ => true,
            };
            if overlaps {
                return Err(refused(
                    "Two members of one source share a folder",
                    "members",
                ));
            }
        }
    }
    Ok(())
}

/// One upstream file, bytes and mode verbatim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamFile {
    /// Path relative to the source path.
    pub path: String,
    pub content: Vec<u8>,
    pub executable: bool,
}

impl UpstreamFile {
    fn manifest_entry(&self) -> ResourceFile {
        ResourceFile {
            relative_path: self.path.clone(),
            digest: sha256_hex(&self.content),
            size: u64::try_from(self.content.len()).unwrap_or(u64::MAX),
            media_type: "application/octet-stream".to_owned(),
            executable: self.executable,
        }
    }
}

/// The bundle digest of upstream files, after checking every path.
fn files_digest(files: &[UpstreamFile]) -> Result<BundleDigest, ValidationError> {
    let mut seen = std::collections::HashSet::with_capacity(files.len());
    for file in files {
        UpstreamPath::parse(&file.path)?;
        if !seen.insert(file.path.as_str()) {
            return Err(refused("An upstream path is repeated", "files"));
        }
    }
    Ok(bundle_digest_v1(
        &files
            .iter()
            .map(UpstreamFile::manifest_entry)
            .collect::<Vec<_>>(),
    ))
}

/// The bundle digest of upstream files (`upstream_digest`), after checking every path. What a
/// pin records, and what a maintainer pins a catalog entry to.
///
/// # Errors
///
/// Refuses an unsafe or repeated path.
pub fn upstream_digest(files: &[UpstreamFile]) -> Result<BundleDigest, ValidationError> {
    files_digest(files)
}

/// Why a source cannot be installed: the Library already has a source of exactly this kind
/// (the same catalog entry, or the same repository, folder, and reference).
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{identity} is already in the Library")]
pub struct SourceAlreadyAdded {
    /// The source's identity, never a self-declared name.
    pub identity: String,
}

/// The upstream files at one commit, as a fetch (or a test) read them. Engine commands take a
/// snapshot as input, so the engine has no git port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamSnapshot {
    pub commit: CommitId,
    pub upstream_digest: BundleDigest,
    pub files: Vec<UpstreamFile>,
}

impl UpstreamSnapshot {
    /// Builds a snapshot, computing its digest.
    ///
    /// # Errors
    ///
    /// Refuses an unsafe or repeated path.
    pub fn new(commit: CommitId, files: Vec<UpstreamFile>) -> Result<Self, ValidationError> {
        Ok(Self {
            commit,
            upstream_digest: files_digest(&files)?,
            files,
        })
    }

    /// Recomputes the digest of the files.
    ///
    /// # Errors
    ///
    /// Refuses an unsafe or repeated path.
    pub fn computed_digest(&self) -> Result<BundleDigest, ValidationError> {
        files_digest(&self.files)
    }

    /// Recomputes the digest and refuses a snapshot whose files do not match it: a cache read,
    /// a test, or a fetch never vouches for itself.
    ///
    /// # Errors
    ///
    /// Refuses an unsafe or repeated path or a digest mismatch.
    pub fn verify(&self) -> Result<(), ValidationError> {
        if self.computed_digest()? == self.upstream_digest {
            Ok(())
        } else {
            Err(refused(
                "The upstream files do not match their digest",
                "upstreamDigest",
            ))
        }
    }

    /// The pin this snapshot would set.
    #[must_use]
    pub fn pin(&self) -> UpstreamPin {
        UpstreamPin {
            commit: self.commit.clone(),
            upstream_digest: self.upstream_digest.clone(),
        }
    }

    /// The member folders a skill source holds: the source path itself when it has a
    /// `SKILL.md`, else every outermost folder that has one, in path order.
    #[must_use]
    pub fn member_folders(&self) -> Vec<Option<UpstreamPath>> {
        let is_entrypoint = |name: &str| name.eq_ignore_ascii_case("SKILL.md");
        if self.files.iter().any(|file| is_entrypoint(&file.path)) {
            return vec![None];
        }
        let mut folders = self
            .files
            .iter()
            .filter_map(|file| {
                let (folder, name) = file.path.rsplit_once('/')?;
                is_entrypoint(name)
                    .then(|| UpstreamPath::parse(folder).ok())
                    .flatten()
            })
            .collect::<Vec<_>>();
        folders.sort();
        folders.dedup();
        folders
            .iter()
            .filter(|folder| {
                !folders
                    .iter()
                    .any(|other| other != *folder && other.contains(folder))
            })
            .cloned()
            .map(Some)
            .collect()
    }

    /// The files of the member folder `path` (every file for `None`), relative to that folder.
    /// A member that is one file (a plugin's agent or command) is that file, by its name.
    #[must_use]
    pub fn member_files(&self, path: Option<&UpstreamPath>) -> Vec<UpstreamFile> {
        member_files_in(&self.files, path)
    }
}

/// The files of the member at `path` among `files`, relative to the member: a folder's files,
/// a file by its name, or every file for `None` (the source path itself).
#[must_use]
pub fn member_files_in(files: &[UpstreamFile], path: Option<&UpstreamPath>) -> Vec<UpstreamFile> {
    files
        .iter()
        .filter_map(|file| {
            let relative = match path {
                None => file.path.as_str(),
                Some(path) if file.path == path.as_str() => {
                    file.path.rsplit('/').next().unwrap_or(&file.path)
                }
                Some(path) => file
                    .path
                    .strip_prefix(path.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))?,
            };
            Some(UpstreamFile {
                path: relative.to_owned(),
                content: file.content.clone(),
                executable: file.executable,
            })
        })
        .collect()
}

/// Whether the Library copy differs from its upstream baseline: some row of the three-way plan
/// changed on the canonical side. Derived on every read, never stored.
#[must_use]
pub fn is_locally_modified(plan: &ThreeWayPlan) -> bool {
    plan.changes.iter().any(|change| {
        matches!(
            change.classification,
            ThreeWayClassification::CanonicalOnly | ThreeWayClassification::Conflict
        )
    })
}

/// A source an agent or the command line proposed: what to fetch, never fetched bytes. The user
/// accepting it opens the install preview; it never installs.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedSource {
    pub url: SourceUrl,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<GitReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<UpstreamPath>,
}

impl ProposedSource {
    /// Validates raw fields from a request.
    ///
    /// # Errors
    ///
    /// Returns the first field that fails source validation.
    pub fn parse(
        url: &str,
        reference: Option<&str>,
        path: Option<&str>,
    ) -> Result<Self, ValidationError> {
        Ok(Self {
            url: SourceUrl::parse(url)?,
            reference: reference.map(GitReference::parse).transpose()?,
            path: path.map(UpstreamPath::parse).transpose()?,
        })
    }

    /// The source kind installing this proposal would record.
    #[must_use]
    pub fn kind(&self) -> UpstreamSourceKind {
        UpstreamSourceKind::Git {
            url: self.url.clone(),
            path: self.path.clone(),
            reference: self.reference.clone(),
        }
    }
}

/// Longest repository text quoted back in [`github_url`]'s refusal.
const MAX_QUOTED_REPOSITORY_CHARS: usize = 128;

/// `owner/repository` on GitHub, as a source URL (`https://github.com/<owner>/<repository>`).
///
/// # Errors
///
/// Refuses anything but two plain GitHub names (ASCII letters, digits, `-`, `_`, and `.`, not
/// starting with `-` or `.`), with the reason as display text; the text it quotes is
/// sanitised and bounded.
pub fn github_url(repo: &str) -> Result<String, String> {
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['-', '.'])
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    match repo.split_once('/') {
        Some((owner, name)) if valid(owner) && valid(name) => {
            Ok(format!("https://github.com/{owner}/{name}"))
        }
        _ => {
            let quoted: String = crate::trust::remote_text(repo)
                .chars()
                .take(MAX_QUOTED_REPOSITORY_CHARS)
                .collect();
            Err(format!("“{quoted}” is not a GitHub owner/repository"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identifiers::UpstreamSourceId;
    use crate::three_way::{ThreeWayFiles, plan_three_way};

    #[test]
    fn spellings_of_one_repository_share_a_source_key() -> Result<(), ValidationError> {
        let key = |url: &str, reference: Option<&str>| -> Result<String, ValidationError> {
            Ok(ProposedSource::parse(url, reference, Some("skills"))?
                .kind()
                .source_key())
        };
        let base = key("https://github.com/acme/skills", Some("main"))?;
        for same in [
            "https://github.com/acme/skills.git",
            "https://github.com/acme/skills/",
            "https://GitHub.COM/acme/skills",
        ] {
            assert_eq!(key(same, Some("main"))?, base, "{same}");
        }
        assert_ne!(key("https://github.com/acme/skills", Some("dev"))?, base);
        assert_ne!(
            key("https://github.com/Acme/skills", Some("main"))?,
            base,
            "path is exact"
        );
        Ok(())
    }

    #[test]
    fn a_marketplace_plugin_is_shown_by_its_location_and_keyed_by_its_catalog()
    -> Result<(), ValidationError> {
        let catalog = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
        let name = UpstreamName::parse("release-tools")?;
        let plugin = |location: ProposedSource| UpstreamSourceKind::Marketplace {
            catalog: catalog.clone(),
            plugin: name.clone(),
            location,
            definition: None,
        };
        let here = plugin(ProposedSource::parse(
            "https://github.com/acme/plugins",
            None,
            Some("plugins/release-tools"),
        )?);
        let elsewhere = plugin(ProposedSource::parse(
            "https://gitlab.example.com/tools/release",
            Some(&"a".repeat(40)),
            None,
        )?);
        assert_eq!(
            here.identity(),
            "github.com/acme/plugins/plugins/release-tools"
        );
        assert_eq!(
            elsewhere.identity(),
            "gitlab.example.com/tools/release",
            "another repository shows as its own host and owner/repository"
        );
        assert_eq!(elsewhere.short_name(), "tools/release");
        assert_eq!(here.source_key(), elsewhere.source_key());
        assert!(
            !elsewhere.is_relocation_of(&here),
            "a move to another repository is never an ordinary update"
        );
        let pinned = plugin(ProposedSource::parse(
            "https://github.com/acme/plugins.git",
            Some(&"b".repeat(40)),
            Some("tools/release"),
        )?);
        assert!(
            pinned.is_relocation_of(&here),
            "another folder or commit of the same repository is"
        );
        assert!(!pinned.is_folder_of(&here), "a folder of a git source only");
        assert!(!here.is_relocation_of(&here));
        Ok(())
    }

    /// The one place the credentials rule for a repository a catalog names is decided.
    #[test]
    fn a_catalog_shares_credentials_only_with_its_own_host_and_owner() -> Result<(), ValidationError>
    {
        let url = SourceUrl::parse;
        let catalog = url("https://github.com/acme/marketplace")?;
        assert!(catalog.shares_host_and_owner(&url("https://github.com/acme/tool")?));
        assert!(catalog.shares_host_and_owner(&url("https://GitHub.com/Acme/tool.git")?));
        assert!(
            !catalog.shares_host_and_owner(&url("git@github.com:acme/tool.git")?),
            "https and scp forms of one owner are different transports"
        );
        assert!(
            !url("ssh://git@github.com/acme/marketplace")?
                .shares_host_and_owner(&url("https://github.com/acme/tool")?),
            "ssh:// and https forms of one owner are different transports"
        );
        assert!(
            !catalog.shares_host_and_owner(&url("https://github.com/other/tool")?),
            "another owner"
        );
        assert!(
            !catalog.shares_host_and_owner(&url("https://github.com/acmecorp/tool")?),
            "an owner that only starts the same"
        );
        assert!(
            !catalog.shares_host_and_owner(&url("https://gitlab.com/acme/tool")?),
            "another host"
        );
        assert!(
            !catalog.shares_host_and_owner(&url("https://github.com.evil.example/acme/tool")?),
            "a host that only starts the same"
        );
        Ok(())
    }

    /// The scp form is relative to the user's home folder and `ssh://` is absolute, so the two
    /// can name different directories under one namespace; another ssh user is another
    /// account. Credentials follow only the same transport form and the same user.
    #[test]
    fn credentials_need_the_same_transport_form_and_ssh_user() -> Result<(), ValidationError> {
        let url = SourceUrl::parse;
        let scp = url("git@git.example.com:acme/catalog")?;
        assert!(scp.shares_host_and_owner(&url("git@git.example.com:acme/tool")?));
        assert!(
            !scp.shares_host_and_owner(&url("ssh://git@git.example.com/acme/tool")?),
            "scp against ssh://"
        );
        assert!(
            !url("ssh://git@git.example.com/acme/catalog")?
                .shares_host_and_owner(&url("git@git.example.com:acme/tool")?),
            "ssh:// against scp"
        );
        assert!(
            !scp.shares_host_and_owner(&url("deploy@git.example.com:acme/tool")?),
            "another scp user"
        );
        let ssh = url("ssh://git@git.example.com/acme/catalog")?;
        assert!(ssh.shares_host_and_owner(&url("ssh://git@git.example.com/acme/tool")?));
        assert!(
            !ssh.shares_host_and_owner(&url("ssh://deploy@git.example.com/acme/tool")?),
            "another ssh:// user"
        );
        assert!(
            !ssh.shares_host_and_owner(&url("ssh://git.example.com/acme/tool")?),
            "a missing ssh:// user against a written one"
        );
        Ok(())
    }

    /// Phase 7: a path segment is percent-decoded once and checked in its decoded form, so an
    /// encoded backslash, a double-encoded dot, or a `;` cannot reach a server that decodes it.
    /// The URL handed to git stays as written.
    #[test]
    fn decoded_path_segments_refuse_separators_and_double_encoding() -> Result<(), ValidationError>
    {
        for refused in [
            "https://github.com/acme%5cother/skills",
            "https://github.com/acme/..%5C..%5Cother",
            "ssh://git@github.com/acme%5c/x",
            "git@github.com:acme/a%5Cb",
            "https://github.com/acme/%252e%252e",
            "https://github.com/acme/a%252eb",
            "https://github.com/acme%252fother/skills",
            "https://github.com/acme/a%25b",
            "https://github.com/acme/skills;x",
            "https://github.com/acme;other/skills",
            "git@github.com:acme/skills;x",
            "https://github.com/acme/a%3bb",
            "https://github.com/acme/a%3Bb",
            "https://github.com/acme/.%2e",
            "https://github.com/acme/%2e",
        ] {
            assert!(SourceUrl::parse(refused).is_err(), "accepted {refused:?}");
        }
        let azure = "https://dev.azure.com/org/My%20Project/_git/repo";
        assert_eq!(SourceUrl::parse(azure)?.as_str(), azure, "kept as written");
        let scp = "git@ssh.dev.azure.com:v3/org/My%20Project/repo";
        assert_eq!(SourceUrl::parse(scp)?.as_str(), scp, "kept as written");
        Ok(())
    }

    /// The namespace is the whole path but the repository, and the port is part of the server:
    /// Azure DevOps and Bitbucket Server put fixed segments before the owner, and GitLab nests
    /// groups.
    #[test]
    fn credentials_follow_the_whole_namespace_and_the_port() -> Result<(), ValidationError> {
        let url = SourceUrl::parse;
        let azure = url("git@ssh.dev.azure.com:v3/evilorg/x/catalog")?;
        assert!(
            !azure.shares_host_and_owner(&url("git@ssh.dev.azure.com:v3/victimcorp/p/secret")?),
            "Azure DevOps organisations behind one fixed first segment"
        );
        assert!(azure.shares_host_and_owner(&url("git@ssh.dev.azure.com:v3/evilorg/x/tool")?));
        assert!(
            !azure.shares_host_and_owner(&url("git@ssh.dev.azure.com:v3/evilorg/y/tool")?),
            "another Azure DevOps project"
        );
        let bitbucket = url("https://bitbucket.example.com/scm/team/catalog.git")?;
        assert!(
            !bitbucket.shares_host_and_owner(&url("https://bitbucket.example.com/scm/other/x")?),
            "Bitbucket Server projects behind /scm"
        );
        let nested = url("https://gitlab.com/group/sub/catalog")?;
        assert!(nested.shares_host_and_owner(&url("https://gitlab.com/Group/Sub/tool")?));
        assert!(
            !nested.shares_host_and_owner(&url("https://gitlab.com/group/tool")?),
            "the parent group"
        );
        assert!(
            !nested.shares_host_and_owner(&url("https://gitlab.com/group/other/tool")?),
            "a sibling subgroup"
        );
        assert!(
            !nested.shares_host_and_owner(&url("https://gitlab.com/group/sub/deeper/tool")?),
            "a child subgroup"
        );
        let ported = url("https://git.example.com:8443/acme/catalog")?;
        assert!(ported.shares_host_and_owner(&url("https://git.example.com:8443/acme/tool")?));
        assert!(
            !ported.shares_host_and_owner(&url("https://git.example.com:9443/acme/tool")?),
            "another port"
        );
        assert!(
            !ported.shares_host_and_owner(&url("https://git.example.com/acme/tool")?),
            "the default port against a written one"
        );
        assert!(
            !url("https://git.example.com/catalog")?
                .shares_host_and_owner(&url("https://git.example.com/tool")?),
            "a path with no namespace shares nothing"
        );
        Ok(())
    }

    /// A plugin moved within its repository only when the location is reached the same way:
    /// another port, user, or transport is another server, even with the same identity.
    #[test]
    fn a_move_within_a_repository_needs_the_same_server() -> Result<(), ValidationError> {
        let catalog = ProposedSource::parse("https://github.com/acme/plugins", None, None)?;
        let plugin = |url: &str, path: &str| -> Result<_, ValidationError> {
            Ok(UpstreamSourceKind::Marketplace {
                catalog: catalog.clone(),
                plugin: UpstreamName::parse("release-tools")?,
                location: ProposedSource::parse(url, None, Some(path))?,
                definition: None,
            })
        };
        let here = plugin("https://git.example.com/acme/tools", "a")?;
        assert!(plugin("https://GIT.example.com/acme/tools.git", "b")?.is_relocation_of(&here));
        for other in [
            "https://git.example.com:8443/acme/tools",
            "ssh://git@git.example.com/acme/tools",
            "git@git.example.com:acme/tools",
        ] {
            assert!(
                !plugin(other, "b")?.is_relocation_of(&here),
                "{other} is another server"
            );
        }
        let scp = plugin("git@git.example.com:acme/tools", "a")?;
        assert!(
            !plugin("deploy@git.example.com:acme/tools", "b")?.is_relocation_of(&scp),
            "another user"
        );
        Ok(())
    }

    #[test]
    fn a_plugin_definition_is_an_object_of_member_fields() {
        for valid in [
            r#"{"skills":["./skills"]}"#,
            r#"{"skills":"./skills","agents":["./a.md"]}"#,
            r#"{"commands":{"deploy":{"source":"./deploy.md"},"inline":{}}}"#,
            r#"{"commands":["./commands"]}"#,
            "{}",
        ] {
            assert!(PluginDefinition::parse(valid).is_ok(), "refused {valid}");
        }
        let long = format!(r#"{{"skills":["{}"]}}"#, "a".repeat(MAX_DEFINITION_BYTES));
        for invalid in [
            "",
            "not json",
            "[]",
            r#""./skills""#,
            r#"{"hooks":"./hooks.json"}"#,
            r#"{"skills":[1]}"#,
            r#"{"skills":{"a":"b"}}"#,
            r#"{"commands":{"deploy":"./deploy.md"}}"#,
            r#"{"commands":{"deploy":{"source":"./d.md","content":"x"}}}"#,
            long.as_str(),
        ] {
            assert!(
                PluginDefinition::parse(invalid).is_err(),
                "accepted {invalid}"
            );
        }
        // A stored or received kind validates its definition on the way in.
        assert!(
            serde_json::from_value::<UpstreamSourceKind>(serde_json::json!({
                "kind": "marketplace",
                "catalog": { "url": "https://github.com/acme/plugins" },
                "plugin": "tools",
                "location": { "url": "https://github.com/acme/plugins" },
                "definition": r#"{"mcpServers":{}}"#,
            }))
            .is_err()
        );
    }

    /// One plugin repository and folder is one source, through whichever catalog it is reached.
    #[test]
    fn a_plugin_reached_through_two_catalogs_is_one_source() -> Result<(), ValidationError> {
        let plugin = |catalog: &str, reference: Option<&str>| -> Result<_, ValidationError> {
            Ok(UpstreamSourceKind::Marketplace {
                catalog: ProposedSource::parse(catalog, None, None)?,
                plugin: UpstreamName::parse("tool")?,
                location: ProposedSource::parse(
                    "https://github.com/acme/tool",
                    reference,
                    Some("plugin"),
                )?,
                definition: None,
            })
        };
        let first = plugin("https://github.com/acme/marketplace", None)?;
        let second = plugin("https://github.com/other/marketplace", Some("v2"))?;
        assert_ne!(first.source_key(), second.source_key());
        assert!(first.is_same_source(&second));
        let elsewhere = UpstreamSourceKind::Marketplace {
            catalog: ProposedSource::parse("https://github.com/acme/marketplace", None, None)?,
            plugin: UpstreamName::parse("other-tool")?,
            location: ProposedSource::parse("https://github.com/acme/tool", None, Some("other"))?,
            definition: None,
        };
        assert!(!first.is_same_source(&elsewhere), "another folder");
        assert_eq!(first.owner(), "acme");
        Ok(())
    }

    #[test]
    fn a_member_that_is_one_file_holds_that_file() -> Result<(), ValidationError> {
        let file = |path: &str| UpstreamFile {
            path: path.into(),
            content: b"x".to_vec(),
            executable: false,
        };
        let snapshot = UpstreamSnapshot::new(
            CommitId::parse(&"a".repeat(40))?,
            vec![file("agents/reviewer.md"), file("agents/reviewer.md.bak")],
        )?;
        let files = snapshot.member_files(Some(&UpstreamPath::parse("agents/reviewer.md")?));
        assert_eq!(
            files
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["reviewer.md"]
        );
        Ok(())
    }

    #[test]
    fn accepted_urls_parse_with_their_identity() -> Result<(), ValidationError> {
        for (url, identity) in [
            ("https://github.com/acme/skills", "github.com/acme/skills"),
            (
                "https://github.com/acme/skills.git",
                "github.com/acme/skills",
            ),
            (
                "https://git.example.com:8443/team/repo",
                "git.example.com/team/repo",
            ),
            (
                "ssh://git@github.com/acme/skills.git",
                "github.com/acme/skills",
            ),
            ("git@github.com:acme/skills.git", "github.com/acme/skills"),
            ("https://xn--80ak6aa92e.com/a/b", "xn--80ak6aa92e.com/a/b"),
        ] {
            let parsed = SourceUrl::parse(url)?;
            assert_eq!(
                parsed.short_name(),
                identity
                    .split_once('/')
                    .map(|(_, rest)| rest)
                    .unwrap_or_default(),
                "{url}"
            );
            assert_eq!(parsed.identity(), identity, "{url}");
        }
        Ok(())
    }

    /// Show source opens an `https://` page built from the host and owner/repository only, for
    /// every accepted spelling, ssh included.
    #[test]
    fn the_web_page_is_https_from_host_and_repository_only() -> Result<(), ValidationError> {
        for url in [
            "https://github.com/acme/skills.git",
            "ssh://git@github.com/acme/skills.git",
            "git@GitHub.com:acme/skills",
            "https://github.com:443/acme/skills/",
        ] {
            assert_eq!(
                SourceUrl::parse(url)?.web_page(),
                "https://github.com/acme/skills",
                "{url}"
            );
        }
        Ok(())
    }

    #[test]
    fn hostile_and_foreign_urls_are_refused() {
        for url in [
            "",
            "ssh://-oProxyCommand=x/y",
            "ssh://git@-oProxyCommand=x/y",
            "-oProxyCommand=x@host:path",
            "git@-host:path",
            "https://github.com/-acme/skills",
            "https://github.com/acme/--upload-pack=x",
            "git@github.com:-acme/skills",
            "https://user:secret@github.com/acme/skills",
            "https://ghp_token@github.com/acme/skills",
            "ssh://git:password@github.com/acme/skills",
            "https://github.com/acme/skills?ref=main",
            "https://github.com/acme/skills#main",
            "https://gіthub.com/acme/skills",
            "https://xn--github.com/acme/../skills",
            "file:///etc/passwd",
            "file://host/repo",
            "ext::sh -c touch% /tmp/pwned",
            "ext::ssh",
            "fd::3",
            "git://github.com/acme/skills",
            "http://github.com/acme/skills",
            "ftp://github.com/acme/skills",
            "/srv/repos/skills",
            "../skills",
            "github.com:acme/skills",
            "https://github.com/acme/skills\n",
            "https://github.com/acme/sk\u{7}ills",
            "https://github.com/acme/my skills",
            "https://github.com",
            "https://github.com/",
            "https://github.com:0/acme/skills",
            "https://github.com:99999/acme/skills",
            "https://github%2ecom/acme/skills",
            "https://github.com\\acme/skills",
            "https://github.com/\u{0430}cme/skills",
            "https://github.com/acme/sk\u{200B}ills",
            "https://github.com/acme/\u{202E}slliks",
            "git@github.com:acme/sk\u{E0041}ills",
        ] {
            assert!(SourceUrl::parse(url).is_err(), "accepted {url:?}");
        }
    }

    /// Phase 5: hosts that reach this computer or its link, and option-like segments hidden
    /// behind percent-encoding, are refused before `git` could run.
    #[test]
    fn loopback_link_local_and_encoded_option_urls_are_refused() {
        for url in [
            "https://localhost/acme/skills",
            "https://LOCALHOST/acme/skills",
            "https://evil.localhost/acme/skills",
            "ssh://git@localhost/acme/skills",
            "git@localhost:acme/skills",
            "https://127.0.0.1/acme/skills",
            "https://127.1.2.3:8443/acme/skills",
            "git@127.0.0.1:acme/skills",
            "https://0.0.0.0/acme/skills",
            "https://169.254.169.254/latest/meta-data",
            "https://127.1/acme/skills",
            "https://2130706433/acme/skills",
            "https://0x7f.0.0.1/acme/skills",
            "https://0177.0.0.1/acme/skills",
            "https://github.com/%2dacme/skills",
            "https://github.com/acme/%2Dupload-pack=x",
            "ssh://git@github.com/%2doProxyCommand=x/y",
            "git@github.com:%2dacme/skills",
            "https://github.com/acme/skills%00",
            "https://github.com/acme/sk%0aills",
            "https://github.com/acme/sk%0Dills",
            "https://github.com/acme/sk%1Fills",
            "https://github.com/acme/sk%7fills",
            "ssh://git@github.com/acme/%1b[31mskills",
            "git@github.com:acme/skills%09",
            "https://github.com/acme/%2e%2e/secret",
            "https://github.com/acme/%2E%2E",
            "https://github.com/acme/a%2eb",
            "https://github.com/acme%2fother/skills",
            "https://github.com/acme/skills%2F..",
            "ssh://git@github.com/acme/%2E%2e/x",
            "git@github.com:acme/%2fetc",
        ] {
            assert!(SourceUrl::parse(url).is_err(), "accepted {url:?}");
        }
        for url in [
            "https://192.0.2.10/acme/skills",
            "https://git.example.com/acme/skills",
            "https://github.com/acme/skills%2d",
            "https://github.com/acme/a%20b",
            "https://github.com/acme/a%7e",
            "https://github.com/acme/a%2",
        ] {
            assert!(SourceUrl::parse(url).is_ok(), "refused {url:?}");
        }
    }

    #[test]
    fn private_and_shared_address_literals_are_named() -> Result<(), ValidationError> {
        for private in [
            "https://10.0.0.1/acme/skills",
            "https://172.16.0.1/acme/skills",
            "https://172.31.255.254/acme/skills",
            "ssh://git@192.168.1.10/acme/skills",
            "git@100.64.0.1:acme/skills",
            "https://100.127.255.1/acme/skills",
        ] {
            assert!(SourceUrl::parse(private)?.is_private_address(), "{private}");
        }
        for public in [
            "https://github.com/acme/skills",
            "https://172.32.0.1/acme/skills",
            "https://100.128.0.1/acme/skills",
            "https://8.8.8.8/acme/skills",
            "https://10.example.com/acme/skills",
        ] {
            assert!(!SourceUrl::parse(public)?.is_private_address(), "{public}");
        }
        assert_eq!(
            SourceUrl::parse("git@GitHub.com:acme/skills")?.host(),
            "GitHub.com"
        );
        assert!(SourceUrl::parse("git@github.com:acme/skills")?.uses_ssh());
        assert!(SourceUrl::parse("ssh://git@github.com/acme/skills")?.uses_ssh());
        assert!(!SourceUrl::parse("https://github.com/acme/skills")?.uses_ssh());
        Ok(())
    }

    #[test]
    fn a_cyrillic_homoglyph_host_is_refused() {
        // "аpple.com" with a Cyrillic а (U+0430).
        let error = SourceUrl::parse("https://\u{0430}pple.com/acme/skills");
        assert!(matches!(error, Err(error) if error.message.contains("ASCII")));
    }

    #[test]
    fn references_follow_check_ref_format_and_refuse_short_commits() {
        for reference in [
            "main",
            "release/v1.2",
            "v1.0.0",
            "feature-x",
            "HEAD",
            "abc",
            "abcd",
            "cafe",
            "2025",
            "20251017",
            "1234567",
            "beef12",
            "0123456789abcdef0123456789abcdef01234567",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(
                GitReference::parse(reference).is_ok(),
                "refused {reference}"
            );
        }
        for reference in [
            "",
            "-u",
            "--upload-pack=x",
            "main:refs/heads/x",
            ":refs/heads/x",
            "+main",
            "*",
            "^main",
            "~main",
            "main..other",
            "..",
            "main@{1}",
            "@",
            "/main",
            "main/",
            "a//b",
            "main.",
            ".hidden",
            "a/.hidden",
            "main.lock",
            "a b",
            "a\tb",
            "ma\u{7}in",
            "ma?in",
            "ma[in",
            "ma\\in",
            "mäin",
            "deadbee",
            "deadbeef",
            "abc1234",
            "0123456789abcdef0123456789abcdef0123456",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde",
            "0123456789ABCDEF0123456789ABCDEF01234567",
            "0123456789abcdef0123456789abcdef012345678",
        ] {
            assert!(
                GitReference::parse(reference).is_err(),
                "accepted {reference:?}"
            );
        }
    }

    #[test]
    fn a_full_commit_reference_names_its_commit() -> Result<(), ValidationError> {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            GitReference::parse(sha)?.commit(),
            Some(CommitId::parse(sha)?)
        );
        assert_eq!(GitReference::parse("main")?.commit(), None);
        assert!(CommitId::parse("main").is_err());
        Ok(())
    }

    #[test]
    fn paths_refuse_traversal_and_pathspec_magic() {
        for path in ["skills/release-notes", "a", "plugins/x/skills/y"] {
            assert!(UpstreamPath::parse(path).is_ok(), "refused {path}");
        }
        for path in [
            "", "/abs", "../up", "a/../b", "a//b", "./a", ":(top)", ":!secret", ":/root", "a\nb",
            "a\u{0}b",
        ] {
            assert!(UpstreamPath::parse(path).is_err(), "accepted {path:?}");
        }
    }

    fn commit() -> CommitId {
        CommitId("a".repeat(40))
    }

    fn file(path: &str, content: &str, executable: bool) -> UpstreamFile {
        UpstreamFile {
            path: path.into(),
            content: content.as_bytes().to_vec(),
            executable,
        }
    }

    #[test]
    fn a_source_round_trips_through_json() -> Result<(), Box<dyn std::error::Error>> {
        let source = UpstreamSource {
            id: UpstreamSourceId::try_new("source-1")?,
            kind: UpstreamSourceKind::Git {
                url: SourceUrl::parse("https://github.com/acme/skills")?,
                path: Some(UpstreamPath::parse("skills")?),
                reference: Some(GitReference::parse("main")?),
            },
            pin: UpstreamPin {
                commit: commit(),
                upstream_digest: BundleDigest::try_new(format!("sha256:{}", "b".repeat(64)))?,
            },
            members: vec![UpstreamMember {
                resource_id: ResourceId::try_new("resource-1")?,
                upstream_path: Some(UpstreamPath::parse("release-notes")?),
            }],
        };
        let encoded = serde_json::to_value(&source)?;
        assert_eq!(encoded["kind"], "git");
        assert_eq!(encoded["url"], "https://github.com/acme/skills");
        assert_eq!(
            encoded["pin"]["upstreamDigest"],
            format!("sha256:{}", "b".repeat(64))
        );
        assert_eq!(serde_json::from_value::<UpstreamSource>(encoded)?, source);
        for kind in [
            UpstreamSourceKind::Marketplace {
                catalog: ProposedSource::parse("https://github.com/acme/marketplace", None, None)?,
                plugin: UpstreamName::parse("superpowers")?,
                location: ProposedSource::parse(
                    "https://github.com/acme/marketplace",
                    None,
                    Some("plugins/superpowers"),
                )?,
                definition: Some(PluginDefinition::parse(r#"{"skills":["./skills"]}"#)?),
            },
            UpstreamSourceKind::KitlingCatalog {
                entry: UpstreamName::parse("anthropic/pdf")?,
            },
            UpstreamSourceKind::Git {
                url: SourceUrl::parse("git@github.com:acme/skills.git")?,
                path: None,
                reference: None,
            },
        ] {
            let encoded = serde_json::to_string(&kind)?;
            assert_eq!(serde_json::from_str::<UpstreamSourceKind>(&encoded)?, kind);
        }
        // Validation runs on the way in, too.
        assert!(
            serde_json::from_value::<UpstreamSourceKind>(serde_json::json!({
                "kind": "git", "url": "ssh://-oProxyCommand=x/y"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<UpstreamSourceKind>(serde_json::json!({
                "kind": "git", "url": "https://github.com/a/b", "reference": "-u"
            }))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn members_may_not_repeat_or_nest() -> Result<(), ValidationError> {
        let member = |id: &str, path: Option<&str>| -> Result<UpstreamMember, ValidationError> {
            Ok(UpstreamMember {
                resource_id: ResourceId::try_new(id)?,
                upstream_path: path.map(UpstreamPath::parse).transpose()?,
            })
        };
        assert!(validate_members(&[member("a", Some("x"))?, member("b", Some("y"))?]).is_ok());
        assert!(validate_members(&[member("a", None)?]).is_ok());
        assert!(validate_members(&[]).is_err());
        assert!(validate_members(&[member("a", Some("x"))?, member("a", Some("y"))?]).is_err());
        assert!(validate_members(&[member("a", Some("x"))?, member("b", Some("x/y"))?]).is_err());
        assert!(validate_members(&[member("a", None)?, member("b", Some("y"))?]).is_err());
        assert!(validate_members(&[member("a", Some("x"))?, member("b", Some("xy"))?]).is_ok());
        Ok(())
    }

    #[test]
    fn a_snapshot_digest_is_recomputed_and_split_by_member() -> Result<(), ValidationError> {
        let snapshot = UpstreamSnapshot::new(
            commit(),
            vec![
                file("one/SKILL.md", "# One\n", false),
                file("one/scripts/run.sh", "#!/bin/sh\n", true),
                file("two/SKILL.md", "# Two\n", false),
            ],
        )?;
        snapshot.verify()?;
        let one = snapshot.member_files(Some(&UpstreamPath::parse("one")?));
        assert_eq!(
            one.iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["SKILL.md", "scripts/run.sh"]
        );
        assert!(one[1].executable);
        assert_eq!(snapshot.member_files(None).len(), 3);
        assert_eq!(
            snapshot.member_folders(),
            [
                Some(UpstreamPath::parse("one")?),
                Some(UpstreamPath::parse("two")?)
            ]
        );
        let single = UpstreamSnapshot::new(
            commit(),
            vec![
                file("SKILL.md", "# x", false),
                file("nested/SKILL.md", "# y", false),
            ],
        )?;
        assert_eq!(single.member_folders(), [None]);

        let mut tampered = snapshot.clone();
        tampered.files[0].content = b"# Changed\n".to_vec();
        assert!(tampered.verify().is_err());
        let mut mode = snapshot;
        mode.files[0].executable = true;
        assert!(mode.verify().is_err(), "the mode is part of the digest");
        assert!(UpstreamSnapshot::new(commit(), vec![file(":(top)", "x", false)]).is_err());
        assert!(
            UpstreamSnapshot::new(commit(), vec![file("a", "x", false), file("a", "y", false)])
                .is_err()
        );
        Ok(())
    }

    fn resource_file(path: &str, digest: &str) -> ResourceFile {
        ResourceFile {
            relative_path: path.into(),
            digest: digest.into(),
            size: 1,
            media_type: "text/markdown".into(),
            executable: false,
        }
    }

    #[test]
    fn locally_modified_derives_from_canonical_rows_of_the_plan() {
        let baseline = [resource_file("SKILL.md", "base")];
        let edited = [resource_file("SKILL.md", "mine")];
        let incoming = [resource_file("SKILL.md", "theirs")];
        let plan = |canonical: &[ResourceFile], observed: &[ResourceFile]| {
            plan_three_way(ThreeWayFiles {
                baseline: &baseline,
                canonical,
                observed,
            })
        };
        assert!(!is_locally_modified(&plan(&baseline, &baseline)));
        assert!(
            !is_locally_modified(&plan(&baseline, &incoming)),
            "upstream only"
        );
        assert!(is_locally_modified(&plan(&edited, &baseline)));
        assert!(is_locally_modified(&plan(&edited, &incoming)), "both sides");
    }

    #[test]
    fn a_proposed_source_validates_every_field() {
        assert!(
            ProposedSource::parse("https://github.com/a/b", Some("main"), Some("skills")).is_ok()
        );
        assert!(ProposedSource::parse("ssh://-oProxyCommand=x/y", None, None).is_err());
        assert!(ProposedSource::parse("https://github.com/a/b", Some("-u"), None).is_err());
        assert!(ProposedSource::parse("https://github.com/a/b", None, Some(":(top)")).is_err());
    }

    /// Two plain GitHub names make a URL; anything else is refused with bounded, sanitised
    /// text.
    #[test]
    fn github_url_accepts_only_two_plain_names() {
        assert_eq!(
            github_url("acme/release-notes_1.x").as_deref(),
            Ok("https://github.com/acme/release-notes_1.x")
        );
        for refused in [
            "acme",
            "acme/",
            "/x",
            "-evil/x",
            "acme/.x",
            "acme/a/b",
            "ac\u{0441}me/x",
            "acme/x y",
            "acme/x?y",
        ] {
            assert!(github_url(refused).is_err(), "accepted {refused:?}");
        }
        let hostile = format!("\u{202e}\u{1b}[31m{}", "x".repeat(1_000));
        let refusal = github_url(&hostile).err().unwrap_or_default();
        assert!(!refusal.contains('\u{202e}') && !refusal.contains('\u{1b}'));
        assert!(refusal.chars().count() < 200, "{refusal}");
    }
}
