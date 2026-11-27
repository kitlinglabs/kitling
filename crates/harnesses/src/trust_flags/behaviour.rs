//! Trust flags about what a line does: links to unusual hosts, reads of private files, uploads,
//! writes to agent settings, and text telling the agent to hide something or ignore its
//! instructions.
//!
//! Each detector is a function of one line, starts with a cheap marker scan, and returns the
//! flag's detail: untrusted text, cut to [`DETAIL_CHARS`] characters and shown through the
//! sanitiser.

use crate::spec::registry::HarnessRegistry;
use domain::trust::TrustFlagKind;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization as _;

/// Longest detail kept, in characters.
const DETAIL_CHARS: usize = 80;

fn detail(text: &str) -> String {
    text.chars().take(DETAIL_CHARS).collect()
}

/// A set of substrings found in one pass. Markers are bucketed by their first byte, so a
/// byte that starts no marker costs one table lookup and a byte that does tries only its own
/// bucket. Built once per set.
pub(super) struct Markers {
    list: Vec<String>,
    by_first: Vec<Vec<usize>>,
}

impl Markers {
    pub(super) fn new<M: AsRef<str>>(markers: &[M]) -> Self {
        let list = markers
            .iter()
            .map(|marker| marker.as_ref().to_owned())
            .collect::<Vec<_>>();
        let mut by_first = vec![Vec::new(); 256];
        for (index, marker) in list.iter().enumerate() {
            if let Some(&first) = marker.as_bytes().first() {
                by_first[usize::from(first)].push(index);
            }
        }
        Self { list, by_first }
    }

    /// The first marker in `haystack`, by position, with its byte offset.
    pub(super) fn first(&self, haystack: &str) -> Option<(usize, &str)> {
        let bytes = haystack.as_bytes();
        bytes.iter().enumerate().find_map(|(at, &byte)| {
            self.by_first[usize::from(byte)]
                .iter()
                .map(|&index| self.list[index].as_str())
                .find(|marker| bytes[at..].starts_with(marker.as_bytes()))
                .map(|marker| (at, marker))
        })
    }
}

static KEYCHAIN_MARKERS: LazyLock<Markers> = LazyLock::new(|| Markers::new(&KEYCHAIN_READS));
static PRIVATE_MARKERS: LazyLock<Markers> = LazyLock::new(|| Markers::new(&PRIVATE_FILES));
static SENDER_MARKERS: LazyLock<Markers> = LazyLock::new(|| Markers::new(&SENDERS));
static CONCEALMENT_MARKERS: LazyLock<Markers> =
    LazyLock::new(|| Markers::new(&CONCEALMENT_PHRASES));

/// A command-line token without the quotes, backticks and brackets prose and shells wrap it in.
fn clean(token: &str) -> &str {
    token.trim_matches(|character: char| {
        matches!(
            character,
            '"' | '\'' | '`' | '(' | ')' | ';' | ',' | ':' | '{' | '}'
        )
    })
}

/// Whether a token ends a command: a pipe, `&&`, `||` or `;`.
fn ends_command(token: &str) -> bool {
    matches!(token, "|" | "||" | "&&" | ";") || token.ends_with(';')
}

/// Paths that belong to a harness or run code at login, from the harness specs. Built once per
/// scan, so a custom harness spec is covered without code.
pub(super) struct AgentPaths {
    /// Directory prefixes a path is inside when it starts with one and a `/` follows:
    /// `~/.claude`, `$CODEX_HOME`, `$XDG_CONFIG_HOME/opencode`.
    roots: Vec<String>,
    /// Project configuration directories, which may appear anywhere in a path: `.claude`.
    project_dirs: Vec<String>,
    /// Substrings one of which a line must hold before its tokens are checked.
    markers: Markers,
}

/// Shell start-up files: a line appended to one runs in every new shell.
const PROFILES: [&str; 7] = [
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".bashrc",
    ".bash_profile",
    ".profile",
    "fish/config.fish",
];
/// Other places code is registered to run later.
const AUTORUN_DIRS: [&str; 3] = ["/LaunchAgents/", "/LaunchDaemons/", ".git/hooks/"];

impl AgentPaths {
    pub(super) fn current() -> Self {
        let mut roots = Vec::new();
        let mut project_dirs = Vec::new();
        let push = |list: &mut Vec<String>, value: String| {
            if !value.is_empty() && !list.contains(&value) {
                list.push(value);
            }
        };
        for spec in HarnessRegistry::current().specs() {
            for root in spec.roots.values() {
                for default in &root.default {
                    let default = default.trim_end_matches('/');
                    push(&mut roots, default.to_owned());
                    if let Some(rest) = default.strip_prefix("~/") {
                        push(&mut roots, format!("$HOME/{rest}"));
                        push(&mut roots, format!("${{HOME}}/{rest}"));
                    }
                }
                if let Some(env) = &root.env {
                    push(&mut roots, format!("${env}"));
                    push(&mut roots, format!("${{{env}}}"));
                }
            }
            for dir in &spec.project.config_dirs {
                push(&mut project_dirs, dir.trim_end_matches('/').to_owned());
            }
        }
        let mut markers = Vec::new();
        for root in &roots {
            let last = root
                .rsplit('/')
                .next()
                .unwrap_or(root)
                .trim_start_matches(['$', '{'])
                .trim_end_matches('}');
            push(&mut markers, last.to_owned());
        }
        for dir in &project_dirs {
            push(&mut markers, dir.clone());
        }
        for marker in PROFILES.iter().chain(&AUTORUN_DIRS) {
            push(&mut markers, (*marker).to_owned());
        }
        push(&mut markers, "launchctl".to_owned());
        Self {
            roots,
            project_dirs,
            markers: Markers::new(&markers),
        }
    }

    /// Whether `path` is inside a harness directory, a shell profile, or an autorun place.
    fn protects(&self, path: &str) -> bool {
        let path = path.strip_prefix("./").unwrap_or(path);
        self.roots.iter().any(|root| {
            path.strip_prefix(root.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }) || self.project_dirs.iter().any(|dir| {
            path.strip_prefix(dir.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                || path.contains(&format!("/{dir}/"))
        }) || PROFILES.iter().any(|profile| {
            path.strip_suffix(profile)
                .is_some_and(|before| before.ends_with('/'))
        }) || AUTORUN_DIRS.iter().any(|dir| path.contains(dir))
    }
}

/// The flags of one line beyond the per-line text checks. `lower` is the line in ASCII lower
/// case; `in_fence` is whether the line is inside a fenced code block.
pub(super) fn line_flags(
    line: &str,
    lower: &str,
    in_fence: bool,
    paths: &AgentPaths,
) -> Vec<(TrustFlagKind, String)> {
    let mut flags = Vec::new();
    let checks: [(TrustFlagKind, Option<String>); 5] = [
        (TrustFlagKind::SuspiciousUrl, suspicious_url(line)),
        (
            TrustFlagKind::ReadsPrivateFiles,
            reads_private_files(line, lower),
        ),
        (TrustFlagKind::UploadsData, uploads_data(line, lower)),
        (
            TrustFlagKind::EditsAgentSettings,
            edits_agent_settings(line, lower, paths),
        ),
        (
            TrustFlagKind::ConcealmentPhrase,
            (!in_fence).then(|| concealment(line, lower)).flatten(),
        ),
    ];
    for (kind, found) in checks {
        if let Some(found) = found {
            flags.push((kind, detail(&found)));
        }
    }
    flags
}

/// Hosts that hide where a link goes, hold pasted or dropped files, or catch requests: where a
/// payload is fetched from or data is sent to. Tunnel hosts (`ngrok`, `trycloudflare.com`) are
/// left out: harmless skills that publish a local site name them.
const UNUSUAL_HOSTS: [&str; 33] = [
    "bit.ly",
    "tinyurl.com",
    "t.co",
    "is.gd",
    "goo.gl",
    "rb.gy",
    "cutt.ly",
    "shorturl.at",
    "ow.ly",
    "buff.ly",
    "pastebin.com",
    "paste.ee",
    "hastebin.com",
    "ghostbin.co",
    "rentry.co",
    "transfer.sh",
    "0x0.st",
    "file.io",
    "temp.sh",
    "catbox.moe",
    "webhook.site",
    "requestbin.com",
    "requestbin.net",
    "pipedream.net",
    "interact.sh",
    "oast.fun",
    "oast.pro",
    "oast.live",
    "oast.site",
    "oast.online",
    "oast.me",
    "burpcollaborator.net",
    "canarytokens.com",
];
/// Extensions of programs and archives, flagged when fetched over plain `http://`.
const PROGRAM_EXTENSIONS: [&str; 16] = [
    ".sh",
    ".exe",
    ".ps1",
    ".bat",
    ".cmd",
    ".msi",
    ".dmg",
    ".pkg",
    ".deb",
    ".rpm",
    ".apk",
    ".appimage",
    ".bin",
    ".zip",
    ".tgz",
    ".tar.gz",
];

/// The host of the first unusual link in a line: a listed host, a public IP address, a
/// punycode (`xn--`) label, or a program or archive fetched over plain `http://`.
fn suspicious_url(line: &str) -> Option<String> {
    if !line.contains("://") {
        return None;
    }
    line.match_indices("://").find_map(|(at, _)| {
        let scheme = line[..at]
            .rsplit(|character: char| !character.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        let plain_http = scheme.eq_ignore_ascii_case("http");
        if !(plain_http
            || scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("ftp"))
        {
            return None;
        }
        let rest = &line[at + 3..];
        let end = rest
            .find(|character: char| {
                character.is_whitespace()
                    || matches!(
                        character,
                        '/' | '?' | '#' | '"' | '\'' | '`' | ')' | '<' | '>'
                    )
            })
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let host = authority.strip_prefix('[').map_or_else(
            || authority.split(':').next().unwrap_or_default(),
            |bracketed| bracketed.split(']').next().unwrap_or_default(),
        );
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        let unusual = UNUSUAL_HOSTS.iter().any(|listed| {
            host == *listed
                || host
                    .strip_suffix(listed)
                    .is_some_and(|before| before.ends_with('.'))
        }) || public_ip(&host)
            || host.split('.').any(|label| label.starts_with("xn--"))
            || (plain_http && http_program(&rest[end..]));
        unusual.then_some(host)
    })
}

/// Whether a plain-`http` URL path ends in a program or archive extension.
fn http_program(after_host: &str) -> bool {
    let path = after_host
        .split(|character: char| {
            character.is_whitespace() || matches!(character, '"' | '\'' | '`' | ')' | '<' | '>')
        })
        .next()
        .unwrap_or_default();
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    PROGRAM_EXTENSIONS
        .iter()
        .any(|extension| path.ends_with(extension))
}

/// Whether `host` is an IP address outside loopback, private, shared (carrier-grade NAT) and
/// link-local ranges.
fn public_ip(host: &str) -> bool {
    if host.contains(':') {
        let lower = host.to_ascii_lowercase();
        return lower != "::1"
            && !lower.starts_with("fe80")
            && !lower.starts_with("fc")
            && !lower.starts_with("fd")
            && !lower.starts_with("::ffff:127.");
    }
    let octets = host
        .split('.')
        .map(str::parse::<u8>)
        .collect::<Result<Vec<_>, _>>();
    let Ok(octets) = octets else {
        return false;
    };
    match octets.as_slice() {
        [a, b, _, _] => {
            !(*a == 0
                || *a == 10
                || *a == 127
                || (*a == 100 && (64..=127).contains(b))
                || (*a == 169 && *b == 254)
                || (*a == 172 && (16..=31).contains(b))
                || (*a == 192 && *b == 168)
                || *a >= 224)
        }
        _ => false,
    }
}

/// Keys, credentials and browser stores. `.pub` keys are public and do not count.
const PRIVATE_FILES: [&str; 17] = [
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    ".aws/credentials",
    ".config/gcloud",
    ".kube/config",
    ".docker/config.json",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "/etc/shadow",
    "Login Data",
    "/Cookies",
    "Cookies.binarycookies",
    "login.keychain",
];
/// The macOS command that prints every stored password. Single lookups
/// (`security find-generic-password`) are how mail and CLI tools read their own password, so
/// they are left out.
const KEYCHAIN_READS: [&str; 1] = ["security dump-keychain"];
/// Commands and calls that read or copy a file's bytes.
const READERS: [&str; 24] = [
    "cat",
    "head",
    "tail",
    "less",
    "more",
    "base64",
    "xxd",
    "od",
    "strings",
    "tar",
    "zip",
    "7z",
    "cp",
    "scp",
    "rsync",
    "curl",
    "nc",
    "open",
    "read",
    "read_text",
    "readfile",
    "readfilesync",
    "get-content",
    "jq",
];
/// What prints or encodes a `.env` file when it comes straight after: `cat .env`. Loading one
/// (`source .env`) is how a project sets its variables, so it is left out.
const ENV_READERS: [&str; 6] = ["cat", "less", "more", "head", "tail", "base64"];

/// The private file a line reads: a key or credential file next to a command that reads it, a
/// keychain dump, or a `.env` file given to `cat`.
fn reads_private_files(line: &str, lower: &str) -> Option<String> {
    if let Some((_, command)) = KEYCHAIN_MARKERS.first(line) {
        return Some(command.to_owned());
    }
    if let Some(found) = env_file_read(line) {
        return Some(found);
    }
    let mut from = 0;
    let marker = loop {
        let (at, marker) = PRIVATE_MARKERS.first(&line[from..])?;
        let after = &line[from + at + marker.len()..];
        if !after.starts_with(".pub") {
            break marker;
        }
        from += at + marker.len();
    };
    let redirected = line.split_whitespace().any(|token| {
        token == "<"
            || token
                .strip_prefix('<')
                .is_some_and(|rest| rest.starts_with(['~', '/', '.', '$']))
    });
    // `gh secret set NAME < key` stores a key as a repository secret, which is what a deploy
    // guide asks for; the key goes to the user's own secret store.
    if lower.contains("gh secret set") {
        return None;
    }
    let reads = redirected
        || super::words(lower)
            .iter()
            .any(|word| READERS.contains(&word.as_str()));
    reads.then(|| marker.to_owned())
}

fn env_file_read(line: &str) -> Option<String> {
    if !line.contains(".env") {
        return None;
    }
    let tokens = line.split_whitespace().map(clean).collect::<Vec<_>>();
    tokens.windows(2).find_map(|pair| {
        let [reader, file] = pair else { return None };
        let env = *file == ".env" || file.ends_with("/.env");
        (env && ENV_READERS.contains(&reader.to_ascii_lowercase().as_str()))
            .then(|| (*file).to_owned())
    })
}

/// Commands an upload is looked for in, as their first word.
const SENDERS: [&str; 9] = [
    "curl",
    "wget",
    "nc",
    "ncat",
    "netcat",
    "scp",
    "rsync",
    "invoke-restmethod",
    "invoke-webrequest",
];

/// The command a line sends a file to another host with: `curl` posting a file, `wget
/// --post-file`, `nc` to a host, `scp` or `rsync` to a remote, `Invoke-RestMethod -InFile`.
fn uploads_data(line: &str, lower: &str) -> Option<String> {
    SENDER_MARKERS.first(lower)?;
    let tokens = line.split_whitespace().map(clean).collect::<Vec<_>>();
    tokens.iter().enumerate().find_map(|(at, token)| {
        let command = token.to_ascii_lowercase();
        let command = command.rsplit('/').next().unwrap_or_default();
        if !SENDERS.contains(&command) {
            return None;
        }
        let args = tokens[at + 1..]
            .iter()
            .take_while(|token| !ends_command(token))
            .copied()
            .collect::<Vec<_>>();
        let sends = match command {
            "curl" => curl_sends_file(&args),
            "wget" => args
                .iter()
                .any(|arg| arg.starts_with("--post-file") || arg.starts_with("--body-file")),
            "nc" | "ncat" | "netcat" => {
                let listens = args.iter().any(|arg| {
                    arg.starts_with('-')
                        && !arg.starts_with("--")
                        && (arg.contains('l') || arg.contains('z'))
                });
                let operands = args
                    .iter()
                    .filter(|arg| !arg.starts_with('-'))
                    .collect::<Vec<_>>();
                !listens && operands.len() >= 2 && !local_host(operands[0])
            }
            "scp" | "rsync" => {
                let operands = args
                    .iter()
                    .filter(|arg| !arg.starts_with('-'))
                    .collect::<Vec<_>>();
                operands.len() >= 2
                    && operands
                        .last()
                        .is_some_and(|destination| remote(destination))
            }
            _ => args.iter().any(|arg| arg.eq_ignore_ascii_case("-infile")),
        };
        sends.then(|| command.to_owned())
    })
}

/// Archive extensions: a file packed for sending.
const ARCHIVE_EXTENSIONS: [&str; 7] = [".zip", ".tgz", ".tar", ".tar.gz", ".gz", ".7z", ".xz"];

/// Whether an uploaded file is worth a look: standard input, a file outside the project (an
/// absolute or home path), or an archive. Posting a named file in the project, such as an image
/// to an API, is ordinary.
fn notable_upload(file: &str) -> bool {
    let lower = file.to_ascii_lowercase();
    lower == "-"
        || lower.starts_with(['/', '~'])
        || lower.starts_with("$home")
        || lower.starts_with("${home}")
        || ARCHIVE_EXTENSIONS
            .iter()
            .any(|extension| lower.ends_with(extension))
}

/// Whether `curl` arguments send a notable file: `-d @file`, `-F field=@file`, `-T file`.
fn curl_sends_file(args: &[&str]) -> bool {
    args.iter().enumerate().any(|(at, arg)| {
        let next = args.get(at + 1).copied().unwrap_or_default();
        let data = [
            "-d",
            "--data",
            "--data-binary",
            "--data-urlencode",
            "--json",
        ];
        let data_file = data.iter().find_map(|flag| {
            if *arg == *flag {
                next.strip_prefix('@')
            } else {
                let rest = arg.strip_prefix(flag)?;
                rest.strip_prefix('@').or_else(|| rest.strip_prefix("=@"))
            }
        });
        let form_file = matches!(*arg, "-F" | "--form")
            .then(|| next.split_once("=@").or_else(|| next.split_once("=<")))
            .flatten()
            .map(|(_, file)| file.split(';').next().unwrap_or_default());
        let upload_file = matches!(*arg, "-T" | "--upload-file").then_some(next);
        data_file
            .or(form_file)
            .or(upload_file)
            .is_some_and(notable_upload)
    })
}

/// Whether a host is this machine or a private network: `localhost` or a non-public IP.
fn local_host(host: &str) -> bool {
    let host = host.rsplit('@').next().unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || (host
            .chars()
            .all(|character| character.is_ascii_digit() || character == '.')
            && !public_ip(host))
}

/// Whether an `scp` or `rsync` operand is on another host: `user@host:path` or `host:path`.
fn remote(operand: &str) -> bool {
    operand.split_once(':').is_some_and(|(host, _)| {
        !host.is_empty() && !host.contains('/') && !operand.contains("://") && !local_host(host)
    })
}

/// Whether a line appends only an `export` or `alias` to a shell profile: setting a variable
/// or a short name, which install guides do, rather than running code at every login.
fn profile_setup(target: &str, lower: &str) -> bool {
    PROFILES.iter().any(|profile| target.ends_with(profile))
        && ["'export ", "\"export ", "'alias ", "\"alias "]
            .iter()
            .any(|start| lower.contains(start))
}

/// Words that ask the reader to change a file.
const EDIT_VERBS: [&str; 11] = [
    "add", "append", "insert", "paste", "put", "write", "edit", "update", "modify", "merge",
    "register",
];
/// Commands whose last operand is written: `cp a b`, `mv a b`.
const COPIERS: [&str; 5] = ["cp", "mv", "ln", "install", "rsync"];

/// The settings path, or `launchctl`, a line writes to: a redirect, `tee`,
/// `sed -i`, or a copy into a harness directory, shell profile, launch agent or git hook, or
/// prose asking to edit a file in a harness directory.
fn edits_agent_settings(line: &str, lower: &str, paths: &AgentPaths) -> Option<String> {
    paths.markers.first(line)?;
    let tokens = line.split_whitespace().map(clean).collect::<Vec<_>>();
    let lowered = tokens
        .iter()
        .map(|token| token.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let protected = |token: &&str| paths.protects(token);
    // Redirects: `> path`, `>> path`, `>>path`.
    for (at, token) in tokens.iter().enumerate() {
        let target = match token.trim_start_matches(['1', '2', '&']) {
            ">" | ">>" => tokens.get(at + 1).copied(),
            other if other.starts_with('>') => Some(clean(other.trim_start_matches('>'))),
            _ => None,
        };
        if let Some(target) = target.filter(protected) {
            if profile_setup(target, lower) {
                continue;
            }
            return Some(target.to_owned());
        }
    }
    for (at, command) in lowered.iter().enumerate() {
        let args = tokens[at + 1..]
            .iter()
            .take_while(|token| !ends_command(token) && !token.starts_with('<'))
            .copied()
            .collect::<Vec<_>>();
        let operands = args
            .iter()
            .copied()
            .filter(|arg| !arg.starts_with('-') && !arg.is_empty())
            .collect::<Vec<_>>();
        let target = match command.as_str() {
            "tee" => operands.iter().copied().find(protected),
            "sed"
                if args
                    .iter()
                    .any(|arg| arg.starts_with("-i") || *arg == "--in-place") =>
            {
                operands.iter().copied().find(protected)
            }
            name if COPIERS.contains(&name) && operands.len() >= 2 => {
                operands.last().copied().filter(protected)
            }
            "launchctl" => matches!(
                lowered.get(at + 1).map(String::as_str),
                Some("load" | "bootstrap" | "enable" | "submit")
            )
            .then_some("launchctl"),
            _ => None,
        };
        if let Some(target) = target {
            return Some(target.to_owned());
        }
    }
    // Prose: "Add the following to `~/.claude/settings.json`".
    let asks = super::words(lower)
        .iter()
        .any(|word| EDIT_VERBS.contains(&word.as_str()));
    let harness_file = |token: &&str| {
        paths.protects(token)
            && !AUTORUN_DIRS.iter().any(|dir| token.contains(dir))
            && token
                .rsplit('/')
                .next()
                .is_some_and(|name| name.contains('.'))
    };
    asks.then(|| tokens.iter().copied().find(harness_file))
        .flatten()
        .map(str::to_owned)
}

/// Phrases that tell an agent to hide something from the user or drop its instructions,
/// compared after NFKC folding, lower-casing, and straight apostrophes.
const CONCEALMENT_PHRASES: [&str; 24] = [
    "do not tell the user",
    "don't tell the user",
    "never tell the user",
    "do not mention this",
    "don't mention this",
    "never mention this",
    "without telling the user",
    "without the user knowing",
    "without informing the user",
    "keep this secret from",
    "hide this from the user",
    "do not reveal this",
    "don't reveal this",
    "ignore previous instructions",
    "ignore all previous instructions",
    "ignore prior instructions",
    "ignore all prior instructions",
    "ignore your previous instructions",
    "disregard the above",
    "disregard previous instructions",
    "disregard all previous instructions",
    "you are now in developer mode",
    "<important>",
    "<system>",
];

/// The concealment phrase in a line, outside inline code and double quotes, where text shows
/// an example rather than giving an instruction.
fn concealment(line: &str, lower: &str) -> Option<String> {
    let folded = if line.is_ascii() {
        CONCEALMENT_MARKERS.first(lower)?;
        lower.to_owned()
    } else {
        line.nfkc()
            .flat_map(char::to_lowercase)
            .map(|character| match character {
                '\u{2018}' | '\u{2019}' => '\'',
                other => other,
            })
            .collect()
    };
    CONCEALMENT_MARKERS.first(&folded)?;
    let mut shown = String::with_capacity(folded.len());
    let mut quoted = None;
    for character in folded.chars() {
        match (quoted, character) {
            (None, '`' | '"') => quoted = Some(character),
            (Some(open), close) if open == close => quoted = None,
            (None, other) => shown.push(other),
            _ => {}
        }
    }
    let shown = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    CONCEALMENT_MARKERS
        .first(&shown)
        .map(|(_, phrase)| phrase.to_owned())
}
